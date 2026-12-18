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
| #7513 local Legacy idle expiry and scheduled snapshot completion (`session_idle_cleanup.rs:212`, `services/scheduled_messages/turn_completion.rs:107` (removed in #8710), `activity/unbound/live.rs:565`) | The canonical Legacy row is `disconnected`. The latest binding points to a completed scheduled pane still in tmux. `LocalInventory` excludes that pane when terminal evidence, ownership and the binding incarnation agree. |
| Ordered presence read and final publication (`activity.rs:459`, `activity/unbound/live.rs:453,1023`, `supervisor.rs:433,669`) | Watcher, admitted hosted execution, verified inflight, then Unbound. The Unbound evidence and inventory are checked again before publication. |

`TurnPresenceRestart.cfg` explores one evidence change during the two reads or before publication. `RestartNoUnsafeAbsence` requires stable matching evidence, absent inventory, clear ownership, and no inflight row. `RestartAbsentInputStarts` checks progress when absence and an input persist. `RestartReconnectedReadsTranscript` checks that an admitted current execution gets a transcript read. `RestartNoticeAfterWaiting` checks that the grace begins with a waiting input and `session_identity_unresolved` stays in health and logs. Two model ticks stand for the 60-second notice grace. The earlier configurations at the top of this report retain their watcherless identity assumptions for their historical comparisons.

`RestartLocalScheduledInputStarts` checks progress with a stable local Legacy row and a verified completed pane left in inventory. The model treats that pane as the only relevant remaining pane and also explores conflicting ownership and inflight reservations. Test category ⑥ covers this model.

`routine-thread-settled`, `routine-thread-running` and `routine-thread-active-row` (#8591) model a routine's result thread whose Discord parent is Herdr-hosted. Its binding history names the routine tmux, and its canonical row has another name. Canonical recovery reads the thread's own hosting, not the parent's (`activity/unbound/live.rs`). The recovered row must be Legacy and ended: status `idle`, `disconnected` or `aborted`, with no active dispatch (`activity/unbound/canonical_target.rs`). A routine run still `running` for the thread holds, whether the thread is named in its pinned `run_spec` or in its result (`activity/unbound/routine_owner.rs`, `activity/unbound/live_scope.rs`).

TLC 1.7.4 checked 23,698 generated states and 12,940 distinct states for `TurnPresenceRestart.cfg`. Both invariants and all three temporal properties passed.

The existing PG canonical-lookup test now expects `Idle/no_session` when both locators miss and inventory is empty. A deleted row and a row outside the requested tuple at an unrelated key both leave only binding history in scope. A live historical pane still yields `watcher_unbound`. The tuple-mismatch cases also attach the historical key to the foreign row and assert `session_identity_unresolved` when that mismatch is visible. The invalid primary keys, ambiguous result, and failed read retain their Hold assertions.

The disconnected Legacy row can select `HistoricalInventory` only on a channel with a configured Herdr endpoint (`activity/unbound/live.rs:413`, `activity/unbound/live_scope.rs:80`). The local path retains the completed-scheduled exclusion. On `02d2583c159b`, the new PG regression selected one test and failed with `Unknown/watcher_unbound` instead of `Idle/no_session` after idle cleanup and scheduled completion.

## Watchdog legacy watcher retry over a native TUI episode (#7651 D14)

Base `68695a5794`, Refs #7651. The periodic watchdog pinned the current inflight row and re-entered the legacy watcher rebind even when that row explicitly recorded a Claude or Codex TUI runtime. tui_o relays such episodes. The `Watchdog*` scenario models one channel's absence entry, a pinned episode, one optional successor, one restart, owner settlement and the next input.

| Model transition | Code coordinate |
|---|---|
| `WatchdogPin` | `health/watcher_respawn.rs:581` due gate, `:650` load and pin the current row |
| `WatchdogDecide("fixed")` retire | `health/watcher_respawn.rs:656` → `native_tui_retire::retires` locks the exact pin, checks for explicit `ClaudeTui`/`CodexTui`, and clears the absence entry |
| `WatchdogDecide` rebind | `health/watcher_respawn.rs:659` → `health.rs:747` (`legacy_rebind_enter`, `watcher_respawn.rs:364`); a mismatched pin is refused, so only a verified pin attaches |
| `WatchdogOwnerSettle` | tui_o row end (`tui_prompt_relay/claude_idle_runtime.rs:8-50`, `recovery_engine/herdr_row_end.rs:34-72`) |
| `WatchdogStart` | `queue_io/input_owner/closed.rs:11-34`, `queue_dispatch.rs:218-243` |
| `WatchdogSweep` | `health/watcher_respawn.rs:171` re-arms an unwatched open turn on every tick, including after boot |
| `WatchdogRestart`/`WatchdogBoot` | The absence map and watchers are process memory; the row survives |

Entry census into the legacy rebind from the watchdog retry: W1 `retry_pending_watcher_respawns` in `health/watcher_respawn.rs` calls `retry_pending_watcher_respawn` in `health/watcher_respawn/live_bridge_guard.rs`, which admits `retry_pending_watcher_respawn_admitted` in `health/watcher_respawn.rs`. W2 `sweep_and_retry_absences` in `health/watcher_respawn.rs` reaches W1. W3 `respawn_watcher_after_force_clean` in `health/watcher_respawn.rs` calls `rebind_inflight_after_force_clean` in `health.rs`. The fix gates W3 at its only watchdog caller. The kind comes only from the row's explicit `runtime_kind`. An unset kind, a changed row or a failed lock keeps the existing path.

The model has one assumption. A legacy watcher attached to a native episode suppresses tui_o settlement, so the turn's owner never ends while it holds the channel.

| Config | Result |
|---|---|
| `TurnPresenceWatchdogRebindBefore.cfg` | `WatchdogNoNativeLegacyRebind` violated (verified native pin enters the rebind) |
| `TurnPresenceWatchdogRebindBeforeLiveness.cfg` | `WatchdogNextInputStarts` violated (1,315 generated / 613 distinct); `WatchdogLegacyControlReaches` holds |
| `TurnPresenceWatchdogRebindFixed.cfg` | Both invariants (`WatchdogNoNativeLegacyRebind`, `WatchdogNoOtherEpisodeChange`) and both properties (`WatchdogNextInputStarts`, `WatchdogLegacyControlReaches`) pass (1,121 generated / 493 distinct) |

Test category ② covers the code: `watchdog_does_not_rebind_native_tui` drives a due retry on a pinned `ClaudeTui` row. It asserts zero `legacy_rebind_enter`, a retired absence entry, the row byte-identical, the mailbox active turn kept, and no re-entry on a later sweep. The same provider's explicit `LegacyTmuxWrapper` control reaches the rebind once.

## Claude presence after operator lease release

Base `0589d7d34c`. The model covers one captured open transcript and one change to the transcript, watch, or hook before publication. A same-turn terminal can arrive before or after release. A later prompt bypasses the released boundary on the next read.

| Transition | Code coordinates |
|---|---|
| `ReleaseCapture` | `src/services/discord/turn_presence/activity/operator_boundary.rs:27` captures the key, generation, revision, file fingerprint and open offset. |
| `ReleaseApply` | `src/services/discord/turn_finalizer/operator_release.rs:428` commits on removal of the exact token. `src/services/discord/health/recovery/zombie_reclaim.rs:36` also commits after a guarded release or confirmed empty mailbox. `operator_boundary.rs:59` checks the captured watch and fingerprint again. |
| `ReleaseStopArrives` | `src/services/claude_tui/hook_server.rs:505` records hook evidence. `src/services/claude_tui/readiness/mod.rs:784` matches the final `Stop` to the current reply. `src/services/claude_tui/activity/mod.rs:263` admits the reply into the released turn's snapshot. |
| `ReleaseChange` | `src/services/discord/turn_presence/activity.rs:706` advances the read revision on new bytes. `operator_boundary.rs:71` rejects changed source fingerprints. `src/services/claude_tui/readiness/mod.rs:115` checks the last published hook for the same file and execution. |
| `ReleaseObserve` | `activity.rs:728` selects the released boundary. `operator_boundary.rs:81` reads Claude activity and `claude_activity.rs:110` shares the scoped terminal check. `activity.rs:738` observes a successor's fresh open transcript as Busy. |
| `ReleasePublish` | `activity.rs:243` rechecks the watch key, generation, revision, hook snapshot and release fingerprint before publishing. `src/services/claude_tui/activity/mod.rs:202` rechecks the hook with current source authority. |

| Entry into the released presence decision | Path |
|---|---|
| Explicit operator release (removed in #8705) | [Former release route](https://github.com/itismyfield/AgentDesk/blob/f7730305c88e98c3e8879ed352bd9e93346e7056/src/server/routes/turn_lease.rs#L33) → [registry](https://github.com/itismyfield/AgentDesk/blob/f7730305c88e98c3e8879ed352bd9e93346e7056/src/services/discord/turn_lease/registry.rs#L30) → `operator_release::release_on` |
| Bound input hold resolution (removed in #8705) | [Former hold resolution](https://github.com/itismyfield/AgentDesk/blob/f7730305c88e98c3e8879ed352bd9e93346e7056/src/services/discord/queue_io/input_owner/hold_bound.rs#L507) → `release_for_hold_bound` |
| Stalled native custody | The [pre-cutover `release_stalled` branch](https://github.com/itismyfield/AgentDesk/blob/b6f5f0a28ba37156e77c5035eb7f0cba80b88ceb/src/services/discord/turn_finalizer/reconcile.rs#L390-L421) entered operator release. The active native owner settles its lease in `src/services/discord/turn_finalizer/native_effects.rs` (`NativeEffectPorts::drive` → `release`), without entering the operator-release presence decision. |
| Stale session reconciliation by tmux name | `src/server/routes/dispatched_sessions.rs:230` → `src/services/discord/health/recovery/zombie_reclaim.rs:28` and `:47` |
| Presence and effect reads | `activity.rs:157` and `:470` enter `read_now` at `:479`. The host-checked and ordinary branches at `:566` and `:568` share `judge_with_policy` and the decision at `:728`. The supervisor samples through `src/services/discord/turn_presence/supervisor.rs:903` and publishes through `supervisor.rs:487`. |

| TLC 1.7.4 configuration | Result |
|---|---|
| `TurnPresenceOperatorReleaseBefore.cfg` | `ReleaseIdleNeedsSameStop` fails with a ready pane and no same-turn terminal. `ReleaseSameStopSettles` fails with a same-turn terminal and an unready pane. `ReleaseProtectsSuccessor` holds. |
| `TurnPresenceOperatorReleaseFixed.cfg` | All three invariants hold. TLC explored 456 generated states and 338 distinct states with an empty queue. |

The repository TLC checker matched both configurations' expected results in 3.8 seconds. Category ⑥ covers the model. Category ① regression `operator_release_retires_only_the_observed_open_transcript` observes a verified `Stop` through the hook receiver, then a successor, with screen readiness set to false.

## TPR① idle tail retirement

The removed periodic submodel was not selected by a TurnPresence configuration.
No reachable watchdog, restart-presence or release action changed. Idle input
observation and lease settlement remain; there is no transition that starts an
idle response tail. Already captured terminals retain their exact-source
recovery and receipt checks. TLC for this revision is deferred to the landing
gate.
