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
