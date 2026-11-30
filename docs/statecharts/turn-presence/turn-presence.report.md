# Watcherless presence identity

Code reference: `97b7f6b352`; design reference: `75726b3b1d`. Main abstracts the strict admission/final-files defects while sharing S1 control flow; it is not an exact replay of the base implementation. This model compares completed admission decisions and publication events, not the last displayed screen against an asynchronously changing process.

The ready/open reader starts without a watcher. Progress cycles indefinitely. A single non-wrapping boundary changes session, owner, spawn/turn nonce, source, or core basis; each is an equality class. Missing and unreadable represent absence and failed guards/read sources respectively. Crash discards the Reading and Boot collects the same surviving row under a new, non-wrapping process identity. A separate unrelated owner epoch bump exercises the one admission retry. Fault recovery occurs before the next read. This deliberately small bound checks one perturbation while proofs exist; it does not establish liveness under indefinitely repeated owner changes or failed reads. Notice is continuous Unknown >= 2, with affected input assumed; durable receipt/HTTP are covered by Rust notice tests.

`accepted` is the last completed admission decision. `published` is cleared at each Begin, so PublicationContinues cannot pass on a retained Busy screen. Work has weak fairness; Progress is never required to stop.

| Config | Expected violations |
|---|---|
| Fixed | none |
| Main / M1 | NoProgressIdentityUnknown, NoProgressIdentityNotice, EventuallyStableBusy, PublicationContinues |
| M2 final-files full row | PublicationContinues |
| M3 session-name only | NoWrongAdmission, NoWrongPublication, NoOldProofAfterObservedBoundary |

The final full runner completed all 65 repository configurations with no manifest mismatch in 219.1 seconds (`models-release.log`). The five presence configurations completed with exactly their expected violations; every configuration stayed below the 300-second CI budget. The final model SHA256 is `48403b68fa116d12c8100368785eee1c590bfd18da3a4619e221cb5335e846e2`.

An isolated Main manifest expecting no violations exits 1; the same isolated Fixed check exits 0. Direct TLC confirms safety counterexamples with exit 12 and temporal counterexamples with exit 13. Fixed directly checks 242,965 generated / 100,392 distinct states, completes with an empty queue and exit 0, and checks both temporal properties. Raw traces and exits are in lane-runs/i7769/logs/s1-2/model-release-direct.log and model-release-traces/. These are model results, not Rust test results.

FinalCheckAndPublish checks a publication event against its sampled inputs, including process identity. It does not establish a global owner lock across external I/O and callback; that additional synchronous fence is outside this change. The one-perturbation bound checks identity change, read fault or restart separately; it does not enumerate every combination of repeated failures and restarts.

- Actual base (`97b7f6b352`): the first strict admission-pair mismatch goes directly to Unbound (inflight_bound.rs:37-41). Its fresh-pair and pinned publication comparisons are both full-row strict (live.rs:578-579).
- S1 M1: first strict pair mismatch -> recollect -> second strict pair mismatch -> Unbound.
- Current Main configuration: reproduces the strict admission/final-files comparison defects, but shares S1 recollection and the projected publication-pair control flow.

In the shared Main/M1 abstraction, repeating the failed two-pair cycle reaches the notice threshold and defeats stable Busy. M2: admit the same execution, read open, pass publication pair, then Progress before FinalCheckAndPublish; the strict final compare at base live.rs:606 can fail every cycle. M3: change a non-session identity between collections or after pinning; name equality accepts a different turn, matching the need for turn_nonce and owner/source axes in both comparison paths.

## Legacy rows of quiet Herdr channels

Code reference: `f55b6ee9d9` (before) and `unbound.rs` `host_scope_result` with `unbound/herdr_vacancy.rs` (after). A configured Herdr channel whose sessions row has no hosted record read `hosted_active_or_unknown` forever. The fix reads a disconnected row with no dispatch and no thread as no session, while the channel keeps no local trace and no host marker and a tmux inventory was read without its session. A failed inventory read holds: `disconnected` does not prove an end (`session_idle_cleanup.rs:129-140,229-236` writes it while an idle tmux session lives), and two equal failures are still no proof. Missing and Retired rows keep their contract on a failed read. It writes and deletes no row: the next launch overwrites it as Pending.

`history.row = "legacy"` starts at rest. `legacyStatus` is `"disconnected"`, or `"other"` for every refusal of `herdr_vacancy::collect`: a live status such as `turn_active`, another terminal status, a dispatch or a thread. A turn nonce left on the row is not activity, because nothing clears it when a turn ends; the row witness keeps it, so a new turn between two reads supersedes the reading. The initial host marker (absent or Herdr), an in-flight row and the tmux inventory (`missing`, `present` or `failed`) also vary. `NewInput` is enabled for a Legacy row only while it is vacant: a channel whose row stays `"other"` is held by design and promised no progress.

| Config | Expected violations |
|---|---|
| LegacyBefore | LegacyVacantNotUnknown, NewInputEventuallyStarts |
| LegacyFixed | none |
| LegacyAnyStatus (status guard removed) | LegacyOnlyVacantIdle |
| LegacyProbeIgnored (inventory guard removed) | LegacyOnlyVacantIdle |

- LegacyBefore: a disconnected row, no marker, quiet -> PresenceEvaluateLegacy answers unknown. NewInput then waits forever.
- LegacyAnyStatus: an `"other"` row, no marker, quiet -> PresenceEvaluateLegacy answers idle.
- LegacyProbeIgnored: a disconnected row, no marker, in-flight row or process, inventory `failed` -> PresenceEvaluateLegacy answers idle.
- LegacyFixed: 24 initial states, 233 generated / 152 distinct states, empty queue, exit 0.

Transitions and their code (`activity` = `src/services/discord/turn_presence/activity`):

| Model | Code |
|---|---|
| `legacyStatus` | `activity/unbound/herdr_vacancy.rs:19-25,53-56` |
| `host`, `runtime`, `legacyRuntime`, `inflight`, `liveProcess` (`clean`) | `activity/unbound.rs:290-296` |
| `tmuxProbe` `present` | `activity/unbound.rs:471-476` |
| `tmuxProbe` `failed` | `activity/unbound.rs:450,460-469` |
| PresenceEvaluateLegacy | `activity/unbound.rs:322-326`, `activity/unbound/live.rs:437,909,1048-1054` |
| nonce change between two reads (outside this scenario) | `activity/unbound/live.rs:501-516` |
| StartNewInput | `owner_input.rs:775-786`, `queue_dispatch.rs:262-283`, launch `herdr_launch.rs:495,552` |
| HistoryRestart, HistoryBoot, RestartReconcileOther | the row and files survive; `host_reconcile.rs:52` leaves a Legacy row |

Entry points that consume the answer (Idle or Unknown); none of them reads the row itself:

| Entry point | Code |
|---|---|
| presence tick, busy-inject clear and queue wake | `supervisor.rs:442-457,665-668` |
| Unknown notice and health reason | `unknown_notice.rs:388-417`, `health/presence_unknown.rs:14,41-43` |
| automatic dequeue | `queue_dispatch.rs:262-283` |
| human input start | `owner_input.rs:775-786`, `owner_input_start_wait.rs:80` |
| external turn start | `health/turn_deliver.rs:148` |
| writer producer presence | `o_writer_host.rs:169-172` |

These are model results, not Rust test results.
