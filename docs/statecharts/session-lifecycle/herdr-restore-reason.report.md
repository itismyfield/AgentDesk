# Herdr restart restore classification

Refs #8280

The Discord intake and headless starts record a successful selector read as `selector_loaded`. The restart pass records `live_reconnected` when the source attach publishes the verified Bound execution. Claude reports a new process resume after its nonce-matched `SessionStart(resume)` and source attachment. A Pending re-entry of that launch reads the same start from the binding log and reports it then. Codex reports it after the nonce's logged resume source passes the saved resume boundary check and attaches as Bound. The Discord stream records `SessionResumed` with `process_resumed` and refreshes the existing one-shot banner. Legacy tmux and headless process starts retain their event reason and banner rules through the same lifecycle emitter. A Herdr turn defers only a selector-based `SessionResumed`; a fresh start keeps its `SessionFresh` row and recovery count.

## Entry points

| Entry | Source coordinates | Evidence and effect |
| --- | --- | --- |
| Claude boot and relay refresh | `src/services/discord/tui_prompt_relay/rehydration.rs:272`, `:296` | Runs the local Herdr restart pass for Claude. |
| Codex boot and relay refresh | `src/services/discord/tui_prompt_relay/rehydration.rs:701`, `:704` | Runs the same pass for Codex under its existing enablement check. |
| Restart row reconciliation | `src/services/discord/recovery_engine/herdr_reader.rs:169`, `:404`, `:459` | Uses the row's endpoint and transition lease. Logs a successful source publication. Missing, withheld and Pending results follow their existing recovery paths. |
| First Discord message and worker retry | `src/services/discord/router/message_handler/intake_turn/worker_entry.rs:7`, `:137`; `src/services/discord/router/message_handler/intake_turn.rs:165`, `:973`, `:1926` | Resolves the selector and later passes the selected host to lifecycle emission. |
| Owner admission and drain | `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:94`; `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:949`, `:1041`; `src/services/discord/queue_io/input_owner/drive.rs:108` | Uses the existing busy or idle path. An owner-driven headless start uses the headless emission path below. |
| Headless turn | `src/services/discord/router/message_handler/headless_turn.rs:666`, `:993`; `src/services/discord/inflight/process_driver_start.rs:17` | Passes the same type of host result. Tmux keeps `db_provider_session_restored` as the lifecycle reason and process-only headless banner suppression still applies. |
| Watcher boot reattachment | `src/services/discord/runtime_bootstrap/queued_recovery.rs:216`; `src/services/discord/recovery_engine/restore_inflight.rs:90`, `:777`, `:1942`; `src/services/discord/recovery_engine/runtime.rs:370` | Restores the in-flight owner and watcher for prior work. |
| Watcher startup and live handoff | `src/services/discord/watchers/lifecycle/restore.rs:17`, `:512`, `:628`; `src/services/discord/watchers/lifecycle/watch_host.rs:30`; `src/services/discord/turn_bridge/runtime_handoff_loop.rs:209`, `:688` | Reads the hosted execution or uses the admitted local source when deciding watcher authority. |
| Herdr row enumeration and lookup | `src/db/dispatched_sessions/hosted_execution.rs:244`, `:313`, `:337`; `src/services/turn_host.rs:143`; `src/services/discord/tui_prompt_relay/herdr_source.rs:61`, `:79` | Node-local lists feed boot. Session-key and canonical lookups feed the turn and attach. The host reconcile verifies the exact execution in `src/services/discord/recovery_engine/host_reconcile.rs:43`. |
| New Claude or Codex process | `src/services/claude/herdr_turn/handoff.rs:163`; `src/services/claude/herdr_turn.rs:339`, `:667`; `src/services/claude/herdr_turn/pending.rs` `pending_source`, `resumed_start_logged`; `src/services/codex/herdr_turn/first_input.rs:250`, `:277` | The provider's existing confirmation supplies the actual resumed provider ID. A Pending re-entry takes it from its own logged `SessionStart(resume)` and its `resume` launch context. |
| Lifecycle and banner | `src/services/discord/turn_bridge/stream_loop.rs:330`; `src/services/discord/turn_bridge/panel_lifecycle.rs:59`; `src/services/discord/turn_bridge/panel_lifecycle.rs:10`, `:17`; `src/services/discord/placeholder_live_events/session_panel.rs:216`; `src/services/discord/placeholder_live_events/mod.rs:443` | Publishes the confirmed lifecycle row, projects it into the session panel and claims the banner once. |

## Model transitions

The three projections share a selector flag, execution evidence, the durable resume proof and separate send, record and banner steps. The model records source reconnects before or after the first message. It allows the owner and parity projections to observe a confirmed successor while preserving each projection's original receipt and refusal transitions.

| Transition | Code coordinates and boundary |
| --- | --- |
| `Boot` | `src/services/discord/runtime_bootstrap/queued_recovery.rs:31`, `:216` starts queue and in-flight recovery. |
| `FirstInput` | `src/services/discord/router/message_handler/intake_turn/worker_entry.rs:7`; `src/services/discord/queue_io/input_owner/ingress.rs:295` accepts the first original. |
| `ReconcileIntake`, `ChooseRoute`, `OwnerSelect`, `ParityAssess` | `src/services/discord/router/message_handler/intake_turn/host_refusal.rs:6`; `src/services/turn_host.rs:217`; `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:94` use host judgment and the existing source condition. |
| `LoadSelector` | `src/services/discord/router/message_handler/intake_turn/session_preparation.rs:46`; `src/services/discord/router/message_handler/headless_turn.rs:659` select the provider ID. `src/services/discord/router/turn_start.rs` `planned_session_strategy_event` withholds a speculative Herdr `SessionResumed` and keeps `SessionFresh`. |
| `ReconnectSource`, `ParityAttach`, `ParityBackgroundAttach` | `src/services/discord/tui_prompt_relay/herdr_source.rs:299` requires the confirmed nonce, unchanged row and source publication. `src/services/discord/recovery_engine/herdr_reader.rs:459` records the result. |
| `ParityPinPathless`, `ParityResolveChild` | `src/services/discord/tui_prompt_relay/herdr_source.rs:322` recovers the nonce baseline. `src/services/turn_host.rs:235` checks the parent's endpoint against the child's execution. |
| `ResumeEnded`, `OwnerWake` from a dead recovery, `ParityResumeConfirmed` | `src/services/discord/recovery_engine/herdr_reader.rs:435` consumes the missing verdict. The successor's resume is proved by `src/services/claude/herdr_turn/handoff.rs:163` or `src/services/codex/herdr_turn/first_input.rs:277`, which also writes the durable `logged` proof. The dead owner wakes only on that relaunch. Parity puts a later successful launch after refusal of the original. |
| `SendRestore`, `RecordRestore`, `ShowRestoreBanner` | Three separate steps: `src/services/claude/herdr_turn.rs:339` sends `ProviderProcessResumed` before the prompt. `src/services/discord/turn_bridge/stream_loop.rs:330` and `src/services/discord/turn_bridge/panel_lifecycle.rs` `record_process_resume` store the lifecycle row. `src/services/discord/placeholder_live_events/mod.rs:443` claims the visible line. |
| `InterruptAfterProof`, `ReenterPending` | The proving attempt ends after the log holds its start but before its send. `src/services/claude/herdr_turn/pending.rs` `pending_source` re-enters and reads that start. Policy `pending-drops-resume` is the code before this fix, which attached the re-entry as a plain reconnect. |
| `ReadinessChanges`, `OwnerWake`, `ParityObserve`, `ParityNativeWake`, `ParityComposerClears` | `src/services/discord/turn_presence/supervisor.rs:597`, `:686`; `src/services/discord/queue_io/input_owner/held_watch.rs:98` re-observe and wake the original. |
| `LosePaneBeforeEffect`, `RecheckEffect`, `OwnerInterrupt`, `OwnerRejectBeforeKey`, `ParityReject` | `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:204`; `src/services/discord/queue_io/input_owner/effect.rs:99`; `src/services/discord/herdr_terminate/root_replaced.rs:269` anchor the effect recheck, changed execution and proven-end refusal. |
| `OwnerClaim`, `ParityNativeClaim`, `ParityHeadlessClaim` | `src/services/discord/queue_io/input_owner/drive.rs:36`; `src/services/discord/recovery_engine/runtime.rs:189`; `src/services/discord/router/message_handler.rs:113` arbitrate the front and active-turn claim. |
| `SubmitExisting`, `SubmitResumed`, `OwnerSubmit`, `ParityInputRule`, `ParitySubmit` | `src/services/discord/queue_io/input_owner/effect.rs:99`; `src/services/claude/herdr_turn/first_input.rs:124`; `src/services/codex/herdr_turn/first_input.rs:37` retain the existing gated writes. |
| `OwnerCatchUp`, `OwnerReceipt`, `ParityObserveReceipt`, `RedriveFront`, `AttachDone`, `ParityPublishReply` | `src/services/discord/queue_io/input_owner/recovery.rs:8`; `src/services/discord/queue_io/input_owner/drive.rs:117`; `src/services/discord/recovery_engine/herdr_admitted_restart.rs:69` anchor redrive, settlement and terminal publication. `OwnerRepeatUnknown` and `ParityResendUnknown` are historical counterexample transitions at this boundary. |
| `ParitySaveComposerHold`, `ParityReadoptIdentity`, `ParityIdentityDeadline`, `ParityComposerDeadline`, `ParityUserControl` | `src/services/discord/queue_io/input_owner/held_watch/readiness.rs:13`; `src/services/discord/queue_io/input_owner/recovery.rs:51`; `src/services/discord/turn_presence/supervisor.rs:387` anchor the existing hold, due-time and identity observations. |

## Verification

- TLC category ⑥. `HerdrMissingBoundAttachAfter.cfg`, `HerdrMissingBoundOwnerAfter.cfg` and `HerdrMissingBoundParityAfter.cfg` check zero events after selector-only and live reconnect paths. `ProvenResumePublishes` takes liveness from the durable proof, so a proof followed by a lost attempt still ends in one recorded event and its banner. `HerdrMissingBoundAttachPendingDropsResume.cfg` is the pre-fix Pending re-entry and must break `ProvenResumePublishes`.
- Rust category ①, Pending re-entry. `a_pending_resume_reentered_after_its_start_reports_one_process_resume_pg` runs the real Herdr turn. A resume launch ends while waiting for `SessionStart(resume)`. The start is then logged, and the Pending re-entry must send exactly one `ProviderProcessResumed`. The following reconnect turn sends none. Before the fix the re-entry sent none.
- Rust category ①, fresh lifecycle. `herdr_turn_start_keeps_fresh_lifecycle_and_defers_selector_resume_pg` runs `emit_planned_session_strategy` with a Herdr host against PostgreSQL. A fresh start must keep its `session_fresh` row, including the recovery count. A selector start must write no row. Before the fix both fresh cases wrote nothing. The planner takes no provider argument, so Claude and Codex share this path.
- `herdr_restart_classifies_reconnect_without_restore_banner` keeps the lifecycle-to-banner rendering check for both providers.
- Run with `cargo test -p agentdesk --lib -- <test name>`. The router test module is compiled by `agentdesk`.

## Observation after deployment

Observe from the first restart after this deployment. Judge each row only after it has real cases. Use the AgentDesk lifecycle API or the panel, not the database.

| Target | Pass condition |
| --- | --- |
| Two nodes × Claude and Codex × idle and busy restart | The first original is delivered once. |
| Live execution reconnect | Zero restore events, banners, recovery notices and reinjections. |
| Real resume, including a Pending re-entry | Exactly one `session_resumed` with reason `process_resumed` per execution. |
| Normal new session on Herdr | `session_fresh` is still recorded and `🆕` is shown. |
| Selector read only | Zero `session_resumed`. |
