# Herdr restart restore classification
<!-- doc-path-refs: removed src/services/discord/recovery_engine/herdr_admitted_restart.rs src/services/discord/recovery_engine/restore_inflight.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/runtime.rs -->
<!-- doc-path-refs: removed src/services/discord/inflight/process_driver_start.rs src/services/discord/placeholder_live_events/mod.rs -->
<!-- doc-path-refs: removed src/services/discord/placeholder_live_events/session_panel.rs src/services/discord/turn_bridge/panel_lifecycle.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/stream_loop.rs -->

Refs #8280

The Discord intake and headless starts record a successful selector read as `selector_loaded`. The restart pass records `live_reconnected` when the source attach publishes the verified Bound execution. Claude reports a new process resume after its nonce-matched `SessionStart(resume)` and source attachment. Codex reports it after the nonce's logged resume source passes the saved resume boundary check and attaches as Bound. The Discord stream records `SessionResumed` with `process_resumed` and refreshes the existing one-shot banner. Legacy tmux and headless process starts retain their event reason and banner rules through the same lifecycle emitter.

## Entry points

| Entry | Source coordinates | Evidence and effect |
| --- | --- | --- |
| Claude boot and relay refresh | `src/services/discord/tui_prompt_relay/rehydration.rs` | Runs the local Herdr restart pass for Claude. |
| Codex boot and relay refresh | `src/services/discord/tui_prompt_relay/rehydration.rs` | Runs the same pass for Codex under its existing enablement check. |
| Restart row reconciliation | `src/services/discord/recovery_engine/herdr_reader.rs:169`, `:404`, `:459` | Uses the row's endpoint and transition lease. Logs a successful source publication. Missing, withheld and Pending results follow their existing recovery paths. |
| First Discord message and worker retry | `src/services/discord/router/message_handler/intake_turn/worker_entry.rs:7`; `src/services/discord/router/message_handler/intake_turn.rs` `Selection::resume`, `TurnStart::launch` | Resolves the selector and later passes the selected host to lifecycle emission. |
| Owner admission and drain | `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:94`; `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:949`, `:1041`; `src/services/discord/queue_io/input_owner/drive.rs:108` | Uses the existing busy or idle path. An owner-driven headless start uses the headless emission path below. |
| Headless turn | `src/services/discord/router/message_handler/intake_turn.rs` `Selection::resume`, `TurnStart::launch`; `src/services/discord/inflight/process_driver_start.rs:17` | Passes the same type of host result. Tmux keeps `db_provider_session_restored` as the lifecycle reason and process-only headless banner suppression still applies. |
| Watcher boot reattachment | `restore_queued_work` in `src/services/discord/runtime_bootstrap/queued_recovery.rs`; `src/services/discord/recovery_engine/restore_inflight.rs:82`, `:335`, `:1022`; `src/services/discord/recovery_engine/runtime.rs:370` | Restores the in-flight owner and watcher for prior work. |
| Watcher startup | [T3 이전 restore](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/watchers/lifecycle/restore.rs#L17), `:512`, `:628`; [T3 이전 watch host](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/watchers/lifecycle/watch_host.rs#L30) | Reads the hosted execution or uses the admitted local source when deciding watcher authority. |
| Herdr row enumeration and lookup | `src/db/dispatched_sessions/hosted_execution.rs:244`, `:313`, `:337`; `src/services/turn_host.rs:143`; `src/services/discord/tui_prompt_relay/herdr_source.rs:61`, `:79` | Node-local lists feed boot. Session-key and canonical lookups feed the turn and attach. The host reconcile verifies the exact execution in `src/services/discord/recovery_engine/host_reconcile.rs:43`. |
| New Claude or Codex process | `src/services/claude/herdr_turn/handoff.rs:163`; `src/services/claude/herdr_turn.rs:339`, `:667`; `src/services/codex/herdr_turn/first_input.rs:250`, `:277` | The provider's existing confirmation supplies the actual resumed provider ID. |
| Lifecycle and banner | `src/services/discord/turn_bridge/stream_loop.rs:330`; `src/services/discord/turn_bridge/panel_lifecycle.rs:59`; `src/services/discord/turn_bridge/panel_lifecycle.rs:10`, `:17`; `src/services/discord/placeholder_live_events/session_panel.rs:216`; `src/services/discord/placeholder_live_events/mod.rs:443` | Publishes the confirmed lifecycle row, projects it into the session panel and claims the banner once. |

## Model transitions

The three projections share a selector flag, execution evidence and a restore-event count. The model records source reconnects before or after the first message. It allows the owner and parity projections to observe a confirmed successor while preserving each projection's original receipt and refusal transitions.

| Transition | Code coordinates and boundary |
| --- | --- |
| `Boot` | `restore_queued_work` in `src/services/discord/runtime_bootstrap/queued_recovery.rs` starts queue and in-flight recovery. |
| `FirstInput` | `src/services/discord/router/message_handler/intake_turn/worker_entry.rs:7`; `src/services/discord/queue_io/input_owner/ingress.rs:295` accepts the first original. |
| `ReconcileIntake`, `ChooseRoute`, `OwnerSelect`, `ParityAssess` | `src/services/discord/router/message_handler/intake_turn/host_refusal.rs:6`; `src/services/turn_host.rs:217`; `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:94` use host judgment and the existing source condition. |
| `LoadSelector` | `src/services/discord/router/message_handler/intake_turn/session_preparation.rs:46`; `Selection::resume` in `src/services/discord/router/message_handler/intake_turn.rs` select the provider ID. `src/services/discord/router/turn_start.rs:421` withholds a speculative Herdr event. |
| `ReconnectSource`, `ParityAttach`, `ParityBackgroundAttach` | `src/services/discord/tui_prompt_relay/herdr_source.rs:299` requires the confirmed nonce, unchanged row and source publication. `src/services/discord/recovery_engine/herdr_reader.rs:459` records the result. |
| `ParityPinPathless`, `ParityResolveChild` | `src/services/discord/tui_prompt_relay/herdr_source.rs:322` recovers the nonce baseline. `src/services/turn_host.rs:235` checks the parent's endpoint against the child's execution. |
| `ResumeEnded`, `OwnerResumeConfirmed`, `ParityResumeConfirmed` | `src/services/discord/recovery_engine/herdr_reader.rs:435` consumes the missing verdict. The successor's resume is proved by `src/services/claude/herdr_turn/handoff.rs:163` or `src/services/codex/herdr_turn/first_input.rs:277`. Parity puts a later successful launch after refusal of the original. |
| `PublishRestore` | `src/services/discord/turn_bridge/panel_lifecycle.rs:59` publishes the event. `src/services/discord/placeholder_live_events/mod.rs:443` claims the visible line. |
| `ReadinessChanges`, `OwnerWake`, `ParityObserve`, `ParityNativeWake`, `ParityComposerClears` | `src/services/discord/turn_presence/supervisor.rs:597`, `:686`; `src/services/discord/queue_io/input_owner/held_watch.rs:98` re-observe and wake the original. |
| `LosePaneBeforeEffect`, `RecheckEffect`, `OwnerInterrupt`, `OwnerRejectBeforeKey`, `ParityReject` | `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:204`; `src/services/discord/queue_io/input_owner/effect.rs:99`; `src/services/discord/herdr_terminate/root_replaced.rs:269` anchor the effect recheck, changed execution and proven-end refusal. |
| `OwnerClaim`, `ParityNativeClaim`, `ParityHeadlessClaim` | `src/services/discord/queue_io/input_owner/drive.rs:36`; `src/services/discord/recovery_engine/runtime.rs:189`; `src/services/discord/router/message_handler.rs:113` arbitrate the front and active-turn claim. |
| `SubmitExisting`, `SubmitResumed`, `OwnerSubmit`, `ParityInputRule`, `ParitySubmit` | `src/services/discord/queue_io/input_owner/effect.rs:99`; `src/services/claude/herdr_turn/first_input.rs:124`; `src/services/codex/herdr_turn/first_input.rs:37` retain the existing gated writes. |
| `OwnerCatchUp`, `OwnerReceipt`, `ParityObserveReceipt`, `RedriveFront`, `AttachDone`, `ParityPublishReply` | `src/services/discord/queue_io/input_owner/recovery.rs:8`; `src/services/discord/queue_io/input_owner/drive.rs:117`; `src/services/discord/recovery_engine/herdr_admitted_restart.rs:69` anchor redrive, settlement and terminal publication. `OwnerRepeatUnknown` and `ParityResendUnknown` are historical counterexample transitions at this boundary. |
| `ParitySaveComposerHold`, `ParityReadoptIdentity`, `ParityIdentityDeadline`, `ParityComposerDeadline`, `ParityUserControl` | `src/services/discord/queue_io/input_owner/held_watch/readiness.rs:13`; [`settle_due` when this report was written](https://github.com/itismyfield/AgentDesk/blob/0cfb9c04681461c9389fbf603308fa0b4487fe06/src/services/discord/queue_io/input_owner/recovery.rs#L51); `src/services/discord/turn_presence/supervisor.rs:387` anchor the existing hold, due-time and identity observations. |

## Verification

- TLC category ⑥. `HerdrMissingBoundAttachAfter.cfg`, `HerdrMissingBoundOwnerAfter.cfg` and `HerdrMissingBoundParityAfter.cfg` passed all nine TLC rule runs. They check zero events after selector-only and live reconnect paths, and eventual publication of exactly one event after confirmed resume.
- Rust category ①. `herdr_restart_classifies_reconnect_without_restore_banner` exercises the lifecycle-to-banner boundary for Claude and Codex. The test supplies the selector and resume evidence at the boundary. Idle and working restart transitions are also represented in the TLC projections.
- Run the regression with `cargo test -p agentdesk --lib herdr_restart_classifies_reconnect_without_restore_banner`. The router test module is compiled by `agentdesk`. The same filter under `adk-discord` selected zero tests in the RED run.
- The live first-message timing and the presence warning depend on operational observations. This slice's targeted checks cover the restore classification. Earlier deployment evidence for the reconnect, recovery notice and prompt behavior is recorded in the issue. [Deployment verification](https://github.com/itismyfield/AgentDesk/issues/8280#issuecomment-7188567862)
