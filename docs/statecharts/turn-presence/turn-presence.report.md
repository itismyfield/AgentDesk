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

## Restart with historical session evidence

Base `9d60fd0b33ef`, Refs #8591 #8328. The restart configuration models the two Unbound holds that precede inventory inspection. `hosted_active_or_unknown` is reached with matching exact and canonical Legacy rows on a hosted channel (`activity/unbound.rs:302–326`). `current_unresolved` is reached with no current name or canonical target and only a binding candidate (`activity/unbound/live.rs:374–395, 823–849`). A Legacy row here has SQL NULL hosted execution and status `disconnected`.

| Entry point at base | Evidence entering the model |
|---|---|
| Boot and turn-mode reconfirmation (`runtime_bootstrap.rs:311`, `runtime_bootstrap/o_writer_host.rs:435`, `recovery_engine/herdr_before_start_restart.rs:28`, `router/intake_dispatch.rs`) | The supervisor observes the registered provider and channel after confirmation. |
| Queued and inflight restore (`runtime_bootstrap/recovery_flush.rs:43`, `runtime_bootstrap/queued_recovery.rs:190`) | An inflight owner holds absence even when a historical candidate is missing from inventory. |
| Boot watcher restore (`watchers/lifecycle/restore.rs`, `restore_tmux_watchers`) and local Codex source admission (`activity/unbound/exact_bound.rs`, `LocalCodexSource`) | A live session or watcher claim blocks absence. A confirmed local Codex turn-mode owner can read its verified rehydrated transcript and request a queue wake after discovery. |
| Claude and Codex source discovery and Herdr reconnect (`tui_prompt_relay/source_tick.rs:27,115`, `recovery_engine/herdr_reader.rs:162`, `tui_prompt_relay/herdr_source.rs:296`) | The same admitted execution reaches transcript reading. |
| First input and subsequent source binding (`router/message_handler/intake_turn/session_preparation.rs:46`, `tui_prompt_relay/hook_observer.rs:86`) | Input can arrive while Unknown or after `Idle/no_session`. A restored provider conversation ID supplies resume context. |
| #7513 local Legacy idle expiry and scheduled snapshot completion (`session_idle_cleanup.rs:212`, `services/scheduled_messages/turn_completion.rs:107`, `activity/unbound/live.rs:565`) | The canonical Legacy row is `disconnected`. The latest binding points to a completed scheduled pane still in tmux. `LocalInventory` excludes that pane when terminal evidence, ownership and the binding incarnation agree. |
| Ordered presence read and final publication (`activity.rs:459`, `activity/unbound/live.rs:453,1023`, `supervisor.rs:433,669`) | Watcher, admitted hosted execution, verified inflight, then Unbound. The Unbound evidence and inventory are checked again before publication. |

`TurnPresenceRestart.cfg` explores one evidence change during the two reads or before publication. `RestartNoUnsafeAbsence` requires stable matching evidence, absent inventory, clear ownership, and no inflight row. `RestartAbsentInputStarts` checks progress when absence and an input persist. `RestartReconnectedReadsTranscript` checks that an admitted current execution gets a transcript read. `RestartNoticeAfterWaiting` checks that the grace begins with a waiting input and `session_identity_unresolved` stays in health and logs. Two model ticks stand for the 60-second notice grace. The earlier configurations at the top of this report retain their watcherless identity assumptions for their historical comparisons.

`RestartLocalScheduledInputStarts` checks progress with a stable local Legacy row and a verified completed pane left in inventory. The model treats that pane as the only relevant remaining pane and also explores conflicting ownership and inflight reservations. Test category ⑥ covers this model.

TLC 1.7.4 checked 9,542 generated states and 5,216 distinct states for `TurnPresenceRestart.cfg`. Both invariants and all three temporal properties passed.

The existing PG canonical-lookup test now expects `Idle/no_session` when both locators miss and inventory is empty. A deleted row and a row outside the requested tuple at an unrelated key both leave only binding history in scope. A live historical pane still yields `watcher_unbound`. The tuple-mismatch cases also attach the historical key to the foreign row and assert `session_identity_unresolved` when that mismatch is visible. The invalid primary keys, ambiguous result, and failed read retain their Hold assertions.

The disconnected Legacy row can select `HistoricalInventory` only on a channel with a configured Herdr endpoint (`activity/unbound/live.rs:413`, `activity/unbound/live_scope.rs:80`). The local path retains the completed-scheduled exclusion. On `02d2583c159b`, the new PG regression selected one test and failed with `Unknown/watcher_unbound` instead of `Idle/no_session` after idle cleanup and scheduled completion.
