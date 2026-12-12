# HerdrRetiredRow — sessions row status after a Herdr execution is retired under a turn

Code SHA: `8caf0e5d8c80b7ebc29a62111b36b4fac7decf03` (Before). `Fence`/`Cleanup` model the r4 fix
(`retired_status_fence.rs`, the live row end disconnect); `ReaderStops` models the r5 fix based on
`62a3523d8910bca77b92e1e42100a9a57a671b33` (`turn_bridge/session_row_writer.rs`): a reader whose owned
inflight row is gone or held by a successor stops its heartbeat and post-loop `turn_active` writes.
`FlushObserves`/`ToolGuard` model r5 fix 1: the tick's dirty flush also releases the writer, and a
released reader's late tool frame records no tool mark or background child. `seen` (a guarded save
read the owned row as gone) is split from `lost` (the writer released); the rule checks `seen`.

## Manual termination and the dedupe mirror (#8128)

The manual comparison uses code `cf726bec6a2eba1b866bff735651006062ae7add` and
`723ad54ff38d6f8977f3a8e12acd873d16c95c13` after repair. All coordinates below refer to the latter.
`Path = "manual"` models a successful operator request through settlement while the exclusion
is held. A failed proof of termination or a failed settlement never enters `ManualRetire`.
The model checks mirror ownership at that boundary. It abstracts the log, marker, listing,
runtime root and current snapshot checks into the logical key, channel and execution.
Execution 0 means ownership could not be proved. Execution 2 is a successor.

| TLC 1.7.4 configuration | ManualCleanup | Broken | Held |
|---|---|---|---|
| ManualBefore | FALSE | OwnedMirrorCleared | OtherMirrorsPreserved, NewTurnRowNotOverwritten |
| ManualAfter | TRUE | None | OwnedMirrorCleared, OtherMirrorsPreserved, NewTurnRowNotOverwritten |

Both configurations allow one new turn. With the old rule, a verified source with an unchanged
file is removed. Starting with an owned `clear` mirror, `ManualRetire` instead leaves the mirror
present in phase `done`. The same step leaves an initial Pending, unavailable or replaced file,
Codex placeholder or channel-only mapping. The new rule clears all five and preserves unproved,
foreign and successor mappings. The row-status rules for force and live end have separate configs.

The HTTP regression `terminate_dedupe_mirror_drops_only_the_proven_execution_pg`
(`herdr_terminate_exit_tests.rs:219`) checks the concrete evidence. On the failing build
`cda80d9cb5db13afa2820ce88e605ad72a58bcdc`, seven cases emitted one drift warning each on
the first poll and the ordinary Claude case left the hook-adopted ID behind. The five preservation
cases passed. The ID and the warning are checked by Rust, outside the state variables.
The poll uses `tui_prompt_relay.rs:713,754` and the unchanged 300 s cooldown at
`idle_relay_drift.rs:77,202`.

## Termination entry points

Paths are relative to `src/services/discord/` unless they start with `src/`. The table covers
production callers of the registered, explicit and scoped termination functions and direct
callers of `retire_confirmed`.

| Entry | Code path | Manual mirror decision |
|---|---|---|
| CLI terminate and POST /api/herdr/terminate | `src/cli/herdr.rs:82` → `src/server/routes/herdr_terminate.rs:39,92,94` (pane-verified and recorded) → `herdr_terminate.rs:678,703,369,380` | Both select the no-postlude arm at `herdr_terminate.rs:385` |
| Discord clear and execution cleanup | `commands/control/clear_teardown.rs:240,256` and `commands/control/clear_teardown/execution_cleanup.rs:115,126` → `herdr_terminate.rs:383` | Each supplies its own postlude |
| Queue force and dispatch kill | `src/services/queue/http_force.rs:83` and `src/services/dispatched_sessions/herdr_kill.rs:58` → `health/consumer_ports.rs:385` → `herdr_terminate/http_force.rs:49,62` | Scoped force postlude |
| Restart and effort restart | `commands/restart/herdr.rs:414` and `commands/effort_restart/herdr.rs:222` → `herdr_terminate/http_force.rs:49,62` | Scoped restart postlude |
| Never-started Pending | `queue_io/input_owner/pending_recovery.rs:56` → `herdr_terminate/never_started.rs:174,183` → `herdr_terminate.rs:556,584` | Scoped retirement |
| Live and restored row end | `recovery_engine/herdr_row_end_live.rs:81` and `recovery_engine/herdr_row_end.rs:551` | Direct retirement |
| Restart recovery and replaced root | `herdr_terminate/restart_recovery.rs:153` and `herdr_terminate/root_replaced.rs:538` | Direct retirement |
| CLI retire of an ended execution | `src/cli/herdr.rs:140,206` | Separate local operation |

## Actions and code

| Action | Code and effect |
|---|---|
| Init | `src/db/dispatched_sessions/hosted_execution.rs:92` supplies the execution. Mirror publication uses `src/services/tui_prompt_dedupe/runtime_binding.rs:192,243`, `src/services/tui_prompt_dedupe/runtime_binding/codex_hook.rs:33` and `src/services/tui_prompt_dedupe/runtime_binding/claude_source.rs:197,226`. |
| Retire | `herdr_terminate.rs:242,251,584` and `recovery_engine/herdr_row_end_live.rs:81` retire and withhold the nonce. Force and live end leave the manual mirror unchanged. |
| ManualRetire | `herdr_terminate.rs:583–602,380–390` checks the end, retires, settles and awaits `herdr_terminate/retired_mirror.rs:11–39` before releasing the exclusion and waking the owner. |
| CanEvict / Owns | `herdr_terminate/retired_mirror.rs:17–32,42–84` requires the listing, marker, channel and execution. The latest non-rejected event must belong to this execution. A Pending may point at the binding or retain its preceding source within the same execution. Only a partial mirror without such events may rely on launch context. `src/services/tui_prompt_dedupe/runtime_binding/binding_access.rs:36,253` reads and conditionally removes the snapshot. Claude binding removal also clears adoption via `src/services/tui_prompt_dedupe/session_rotation.rs:229`. |
| Blocked / Write | `src/db/dispatched_sessions/hook_update.rs:48,73` and `src/db/dispatched_sessions/retired_status_fence.rs:16` guard active status writes by nonce. |
| ReaderWrite | `turn_bridge/session_row_writer.rs:26–45` releases the writer on loss. `turn_bridge/stream_tick.rs:577` reports the dirty flush. |
| NextPreflight | `turn_bridge/stream_tick/runtime.rs:165,184` observes the next guarded save. |
| ToolUse | `turn_bridge/stream_loop/tool_arms.rs:107,193` → `turn_bridge/stream_loop/tool_arms/session_activity.rs:10,21` gates the mark and child registration. |
| ForcePostlude | `src/services/queue/cancel_effects.rs:357,368` → `src/services/turn_orchestrator/retired_exclusion.rs:113` → `src/db/dispatched_sessions/hosted_execution/http_force.rs:31` disconnects the row. |
| LiveEnd | `recovery_engine/herdr_row_end_live.rs:118–139` disconnects, settles and cancels the reader in one modeled step. |
| Heartbeat | `turn_bridge/stream_tick.rs:676–697` posts working when the 30 s timer at `turn_bridge/session_row_writer.rs:6,44` is due. |
| BridgeExit | `turn_bridge/post_loop_finalize.rs:457` publishes active status when permitted. |
| BridgeFinal | `turn_bridge/completion_postlude.rs:213–225` conditionally posts the terminal status. |
| StaleTick | `src/domain/lifecycle.rs:5` and `src/services/stale_turn_reconciler.rs:682,698` select a stale heartbeat after 300 s. |
| Sweep | `src/services/stale_turn_reconciler.rs:741–755` rechecks and writes idle. |
| Install | `src/db/dispatched_sessions/hosted_execution.rs:519` installs a new Pending. |
| NewTurn | `adk_session.rs:216,238` and `session_locator.rs:488` start a new turn. The model includes publication of its successor mirror in this step. |
| NewTurnEnd | `turn_bridge/post_loop_finalize.rs:443–444` and `turn_bridge/completion_postlude.rs:217` post idle for the new turn. |
| Restart | `recovery_engine/restore_inflight.rs:89,111` restores surviving inflight rows after the old process and reader exit. |
| PresenceStale | `turn_presence/activity.rs:32,781–789` leaves busy after 600 s without growth in the absence of supplementary busy evidence. |

## Force and live end results (statechart, plain TLC)
| cfg | Breaks | Holds |
|---|---|---|
| Before (force) | LostReaderNeverWrites, NoRevival, EndedTurnNotSelectable, RowSettles | NewTurnNotRefused, NewTurnRowNotOverwritten, PresenceLeavesBusy |
| After (force, r4+r5) | — | all |
| LiveEndBefore | LostReaderNeverWrites, NoRevival, EndedTurnNotSelectable | NewTurnNotRefused, NewTurnRowNotOverwritten, RowSettles (stale sweep), PresenceLeavesBusy |
| LiveEndAfter | — | all |
| NewTurnBefore (r4 only + one new turn) | LostReaderNeverWrites, NoRevival, EndedTurnNotSelectable, NewTurnRowNotOverwritten, RowSettles | NewTurnNotRefused, PresenceLeavesBusy |
| NewTurn (r4+r5 + one new turn) | — | all |
| NoNonce (fence without the new-nonce exemption, no reader stop) | LostReaderNeverWrites, NewTurnNotRefused, NoRevival, EndedTurnNotSelectable, NewTurnRowNotOverwritten, RowSettles | PresenceLeavesBusy |
| NewTurnFlushBefore (NewTurn without FlushObserves) | LostReaderNeverWrites, NoRevival, EndedTurnNotSelectable, NewTurnRowNotOverwritten | NewTurnNotRefused, RowSettles, PresenceLeavesBusy |
| NewTurnToolBefore (NewTurn without ToolGuard) | LostReaderNeverWrites, NewTurnRowNotOverwritten, RowSettles | NoRevival, EndedTurnNotSelectable, NewTurnNotRefused, PresenceLeavesBusy |
| Restart (Before + one restart) | LostReaderNeverWrites, NoRevival, EndedTurnNotSelectable | RowSettles, PresenceLeavesBusy, NewTurnNotRefused, NewTurnRowNotOverwritten |

The Before counterexample is the observed order: retire, force postlude `disconnected`, the reader's
next `working` hook writes `turn_active`, and its heartbeat keeps the row fresh so the stale sweep
never qualifies it.

NewTurnBefore keeps the gap r4 left: once a new execution is installed the fence no longer
applies, and the force-cancelled reader's heartbeat marks the new turn's row active. With the
reader stop (NewTurn) the lost reader writes nothing, so the new turn's row is its own.
Presence is computed from the transcript, not the row, and leaves busy in every cfg.

The eight earlier cfgs set `FlushObserves` and `ToolGuard` TRUE so they keep checking what they
checked before; the two new Before cfgs each drop one of them. The P2 that post-loop removal is not
caught by these cfgs is not addressed here.
