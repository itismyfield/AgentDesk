# Routine run: direct turn admission

For a routine agent action, a claimed run resolves its target, attempts a
non-turn Discord notice, submits directly through the target bot's turn-start
port, and commits only after accepted admission (#9742, #9747).
A channel run targets the primary channel. A thread run, including an
unspecified mode, targets a fresh public thread; setup failure never falls
back to the primary channel. The compatibility outcome `input_enqueued`
means **turn start accepted**, including queued admission, not that the turn
executed or a provider answered.

`PostPromptOk` and `PostPromptFailed` change the notice result, not the
admission count or phase. The model does not distinguish the full-text option
from a start line, individual chunks or timeouts; skipping the abstract post
step has no effect on admission. `SubmitTurn` sends the request after the
notice attempt and a live-claim check. `AdmitTurn` records the actual accepted
receipt, separate from `CommitTurnStarted`. Refusal ends the run as failed.
Neither refusal nor a crash before commit consumes the checkpoint or
`quiet_until`. Unconfirmed requests can be interrupted. After confirmed
acceptance but before commit, a crash can leave an accepted turn and an
interrupted run with unchanged progress. `ReplayOrigin` represents reusing
the same origin, `routine:{id}:run:{run_id}`, without a second admission for
that origin. After recovery marks the admitted but unsettled run interrupted, a later
periodic run may re-evaluate the same detection and admit a turn under its
own run ID and origin. Deduplication applies only to the same origin; it is
not exactly-once delivery across runs.

When one fire per window is required, the committed window end suppresses
another check in that window. The model uses two runs, two open KST slots,
and closed slots around them. A claim may span slots and only the selected
node may take it. In production, `store/scheduled_claim.rs` filters and locks
due rows, then rechecks placement. The model alternates nodes without
introducing a node lease.

A wake-watch can expire on an unavailable selected node, and an unsatisfied
check does not consume the registration. Expiry prevents a new submission:
an in-flight request made before the deadline may be confirmed and committed
after it. Expiry must not overwrite accepted admission. A successful commit
completes and pauses the one-shot; an interruption before the commit does
not assert a completed wake. The model separates the external admission from
that commit, rather than assuming a single database/outbox transaction.

| Config | Expected result |
|---|---|
| Channel, Thread, Script, CheckWindow, WakeWatch | No invariant breaks. A claimed run terminates under weak fairness of run progress. |
| SplitEnqueue | Claimed → prepared → completed without a turn receipt violates `SuccessRequiresAdmission`. |
| PostStartsTurn | Notice posts input without admission; a subsequent submit/accept can admit twice. |
| FailedNoticeBlocks | Ready → failed notice disables submission before the deadline. |
| RefusalConsumesProgress | Refusal changes checkpoint and quiet before success. |
| LateSubmit | Prepared run submits at or after the wake-watch deadline. |
| ExpireAdmitted | An accepted wake-watch run expires before its success is recorded. |
| Resend | Crash after admission, then a same-origin retry admits again. |
| DropCheckpoint | A committed detection is not saved and can fire again in the next window. |
| DropQuiet | A second check can occur within the quiet window and emit a second input. |
| PrimaryFallback, SharedThread | A thread run targets the primary channel or an earlier run's thread. |
| ScriptAgent | A script-only run admits a turn. |

A Discord notice or thread may survive a refused start or a failed commit.
The model does not assert exactly one network post, completeness of a
multi-chunk notice, thread creation, transport delivery after request loss,
provider response, or a verified binding. Admission deduplication is
abstracted as recognition of the same origin ID; notification provenance and
nonce enforcement belong to integration tests. Existing fenced cleanup of an
idle Claude or Codex Herdr execution remains outside this model.

## Production transition anchors

| Transition | Rust entry point |
|---|---|
| Claim and Check | [`RoutineStore::claim_placed_due_runs`](../../../src/services/routines/store/scheduled_claim.rs), [`execute_claimed_script_run`](../../../src/services/routines/runtime/claimed.rs) |
| PostPromptOk / PostPromptFailed | [`channel_input::post_prompt_notice`](../../../src/services/routines/channel_input.rs) |
| SubmitTurn | [`channel_input::deliver`](../../../src/services/routines/channel_input.rs) invokes `start_agent_turn`; [`HttpStart::start_after_ready`](../../../src/services/discord/health/headless_turn.rs) invokes [`RoutineInputClaim::check`](../../../src/services/routines/discord_port.rs) after readiness and before admission |
| AdmitTurn / AdmitTurnRefused | [`HealthRegistry::start_agent_turn` / `start_routine_turn`](../../../src/services/discord/health/routine_ports.rs): scoped admission and accepted-status check |
| CommitTurnStarted | [`RoutineStore::complete_agent_input`](../../../src/services/routines/store/terminal_outcomes.rs) → [`close_run_guarded`](../../../src/services/routines/store/recovery.rs) |
| Expire / RecoverInterrupted | [`expire_run_if_due`](../../../src/services/routines/store/terminal_outcomes.rs), [`recover_stale_running_runs`](../../../src/services/routines/store.rs) |
| ReplayOrigin | [`start_routine_turn`](../../../src/services/discord/health/routine_ports.rs): look up the stable origin before starting |

## Targeted TLC evidence

With TLC 1.7.4, the five fixed configurations finished with no violations
(`STEP_RC=0`), checking 88,290 distinct states each for Channel and Thread,
19,368 for CheckWindow, 610 for Script, and 51,960 for WakeWatch.
Direct runs of the six added mutants and the revised Resend mutant
reported invariant violations (`STEP_RC=12`). The shortest traces contained
4 states for SplitEnqueue, PostStartsTurn and FailedNoticeBlocks;
6 for RefusalConsumesProgress; 7 for LateSubmit and Resend; and 9 for
ExpireAdmitted. The model runner separately verifies the full expected
violation sets, including secondary violations after the first one is removed.

## Screen continuation (#9014)

Implementation anchors use commit `57a43935a5`.

The `screen_fixed` script policy adds `screen_wait`, `screen_ready`,
and `screen_resuming`. The original due claim increments the run ID. An
AskScreen saves the next screen generation and checkpoint; completion
records the generation before the resume claim. ResumeClaim leaves the run
ID and placement unchanged, consumes its saved checkpoint and marks that
generation claimed. A screen-resumed script can request another generation
or finish without rechecking the original trigger. The interrupted branch
closes the run; it does not retry a started lease. The decision-wait model
separately checks the linked reference, deadline and two-worker competition.

The old admission, input deduplication, checkpoint, check-window, target and
placement rules remain unchanged. Screen-specific invariants check the same
run and placement during the wait and claim, claims only after completion,
checkpoint preservation, and no ordinary input receipt. The finite model
permits two distinct due run IDs and up to two screen generations per run.
Expiry bookkeeping is abstracted to terminal outcome; the distinction
between link expiry and routine expiry is checked in RoutineDecisionWait.

| Transition | Implementation anchor |
|---|---|
| AskScreen | `src/services/routines/runtime.rs:538` → `store/screen_wait.rs:62` |
| CompleteScreen | `src/services/routines/store/screen_wait.rs:231,253,262` |
| ExpireScreen | `src/server/routine_runtime.rs:63` → `src/services/routines/store/screen_wait.rs:174,189` |
| ResumeClaim | `src/services/routines/store/scheduled_claim.rs:51,117` → `store/screen_wait.rs:121` |
| ResumeTick | `src/services/routines/runtime/claimed.rs:57–94` |
| FinishScreenRun | `src/services/routines/runtime/claimed.rs:214` |
| RecoverScreenInterrupted | `src/server/routine_runtime.rs:75` → `src/services/routines/store.rs:738` |

Direct TLC 1.7.4, one worker, fingerprint seed 0:
`RoutineRunScreenFixed.cfg` returned rc=0, 7,366 generated / 3,950 distinct
states, no outstanding queue. Existing expected violation sets are retained.
This is model evidence, not Rust build, PG test or live desktop evidence.

The targeted two-model runner matched every expected result: 26/26 configs,
0 incomplete, 53.9 seconds, final `STEP_RC=0`.

## Scheduled owner readiness before claim (#8484)

Baseline: `467f78c879a596fac870738e9f8e02a0ac22ff44`; this section models
the scheduled placement change against that checkout. A due agent action in
channel, thread or unspecified (thread) mode requires the resolved local
owner to be reconciled and not restart-pending. The model distinguishes
either blocking reason from ready; if both reasons apply, the owner remains
blocked. The scheduled placement check precedes allocating a run or a lease.
A blocked candidate stays due, with the same slot, no additional run and no
failure or progress consumption. An owner becoming ready changes only the
readiness state; it does not itself allocate a run. The assigned node alone
may claim, using the same atomic claim transition. Script mode and agentless
placement bypass this added owner condition, including while an abstract
owner is unready.

A screen completion makes the existing run eligible for the same scheduled
placement filter, using the saved run specification. The owner or selected
node may be different at completion. An unready owner cannot claim the
continuation; a ready owner at the selected node resumes the existing run
and generation and consumes its saved checkpoint, not another due execution
or ordinary input. Expiry is still a separate close path.

The four dedicated configurations explore all five placement modes, one
due slot, two possible nodes and one screen generation, without a clock
advance. The pre-existing configurations retain their two due slots, two
screen generations and time policies. The dedicated screen
scenario abstracts a script that requests a screen gate in an agent mode,
rather than the ordinary turn-admitting branch of that script.
`ReconcileSpec` applies weak fairness to `Claim` and the existing
`Work` action, but not to `OwnerReady`; readiness may never arrive.
`ReadyDueEventuallyClaimed` checks eventual single claim if eligible,
and `ReadyScreenEventuallySettles` checks same-generation resume or
independent expiry after eligibility. `ReadyLocalClaimEnabled` and
`ReadyLocalResumeEnabled` check that eligibility actually enables the
local action. No readiness guarantee is asserted for an unavailable owner.
The model does not model the interval between the placement predicate
and the PG transaction or a new restart after that predicate has passed;
that later race retains the delivery-side guard. Nor does it model manual
or hook admission, real clocks, or config and gateway lookup failures.

| Config | Safety / liveness expectation |
|---|---|
| ReconcileBefore | The old due-claim policy accepts a blocked owner; `NoUnreadyDueClaim` breaks. |
| ReconcileFixed | All five modes: deferred slot and local single claim for channel/thread/default; script/agentless bypass owner state; existing intake rules. |
| ReconcileScreenBefore | Screen done → blocked owner → resume without readiness; `NoUnreadyResumeClaim` breaks. |
| ReconcileScreenFixed | No violation; common readiness filter, same run and generation, no duplicate resume or input. |

| Transition | Production entrypoint |
|---|---|
| OwnerReady (TLA lines 49–51) | Initial flags: `src/services/discord/runtime_bootstrap/shared_data.rs:100–101`. Reconciliation completion: `src/services/discord/bot_runtime.rs:118–130`, reached from `runtime_bootstrap.rs:448`, `runtime_bootstrap/queued_recovery.rs` (`complete_active_reconcile`) or `runtime_bootstrap/recovery_flush.rs:26` under `src/services/discord/`. Rollback and promotion unfence clear pending in `src/services/discord/shared_state.rs:493–505,513–516`. Only the conjunction is ready. |
| ClaimAt(node) candidate eligibility (TLA lines 53–62) | `src/server/routine_runtime.rs:257–265,353–374` → `src/services/discord/health/routine_ports.rs:37–47,63–99` → `src/services/discord/health/runtime_resolve.rs:331`. The acquire reads at `routine_ports.rs:17–20` are also used at each delivery guard in `routine_delivery.rs:45,106–110,144,161` in the same directory. |
| ClaimAt(node) atomic PG claim (TLA lines 53–62) | `src/services/routines/store/scheduled_claim.rs:45–76,89–114` → `src/services/routines/store/execution_modes.rs:9` → `src/services/routines/store.rs:290–332` |
| CompleteScreen / ResumeClaimAt(node) (TLA lines 150–169) | `src/services/routines/store/screen_wait.rs:231,253,262`; `src/services/routines/store/scheduled_claim.rs:49–76,115–117` → `src/services/routines/store/screen_wait.rs:118–167` |
| NextRun / due advance and terminal accounting (TLA lines 141–142) | `src/services/routines/store/recovery.rs:110–153`; distinct from an unselected candidate |
| Existing script/agentless bypass | `src/services/discord/health/routine_ports.rs:57–59` → `src/server/routine_runtime.rs:368` |
| Manual and hook (outside the new scheduled claim policy) | `src/server/routes/routines/handlers.rs:588,611` and `src/server/routes/routines/hook.rs:59` → `handlers.rs:496,524` → `helpers.rs:72–84` → `src/services/discord/health/routine_ports.rs:28–35,77–80`; no scheduled owner predicate |

The modeled owner eligibility is a read-only predicate; no claim, failure
accounting, lease, checkpoint or due update runs when it rejects a candidate.
The same-origin and slot-count invariants are separate from the readiness
invariants; the PG regression is needed to prove that concrete DB fields
remain unchanged and only one contender acquires the original slot.

Direct TLC 1.7.4, one worker, fingerprint seed 0:

| Config | Result |
|---|---|
| ReconcileBefore | rc=12, `NoUnreadyDueClaim`: thread, unreconciled, Init → ClaimAt (2 states) |
| ReconcileFixed | rc=0, 888 generated / 468 distinct states, queue empty |
| ReconcileScreenBefore | rc=12, `NoUnreadyResumeClaim`: thread, Init → ClaimAt → AskScreen → CompleteScreen (unreconciled) → ResumeClaimAt (5 states) |
| ReconcileScreenFixed | rc=0, 566 generated / 328 distinct states, queue empty |

Both before/after pairs use the same invariants, including local eligibility,
at-most-one slot claim and duplicate input or screen claim exclusion.
These are model results, not PG/Rust or live runtime evidence.

The repository checker, scoped from the outset to RoutineRun only
(existing 18 plus new 4 configurations), matched every expected safety
and liveness result: 22/22 configs, 0 incomplete, 78.5 seconds,
final `STEP_RC=0` (two jobs, verified repository TLC jar).
The four new configurations took 4.6, 3.5, 4.1 and 3.3 seconds respectively,
including the fairness precheck and individual property checks.
