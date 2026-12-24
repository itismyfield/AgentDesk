# #8487 shutdown grant and unresolved native custody

Observed baseline: `bd9e0be7537c14df22fbe06bb75cf3692ed229fd`; rechecked against `a16840576f3eff1d92f36a152030afc6c79fb882`. This model joins the shutdown
boundary of [InputDriveLifecycle](InputDriveLifecycle.tla), the retained-native
case of [ChannelSettlement](../native-settlement/ChannelSettlement.tla), and the
owed-retention classification of [CatchUpFrontier](../catch-up-frontier/CatchUpFrontier.tla).
None of those models previously expressed the grant/publication race together
with the acceptance marker of a native-held original. Their queue ownership,
no-first-key recovery and catch-up frontier rules are unchanged.

## State and transitions

Two original inputs are distinct: A has an unresolved native attempt and B is
still eligible for the owner drive. The model interleaves one deferred-restart fence and possible rollback, one
terminal shutdown publication, one boot, a pending actor request for B, a
successful grant/return, and A's late
native release. For B, recovery from a grant or handoff before submission
abstracts the existing exact no-first-key recovery; it is not permission to
replay A. Once B submits, the model counts that submission and does not model a
second uncertain attempt. For A, `unsettled` covers retained native custody
rather than specifically the provisional Keyed phase; `caseType = "prior"`
denotes only the eligible previous-epoch unresolved Keyed attempt without
receipt or control evidence. The persisted legacy registration epoch 0 qualifies
only for an uncertainty notice, never for unkeyed replay: the active channel epoch
is nonzero and a new registration records that epoch. Current-epoch, controlled, receipted, bot-authored and synthetic cases
do not cause an uncertainty notice; nonhuman fixtures need no acceptance marker. For those cases eventual exact settlement
continues through the existing native paths.

| Model action | Entry points and corresponding boundary |
|---|---|
| Request, DeferredBegin, Shutdown, Rollback | `src/services/discord/runtime_bootstrap/shutdown.rs:20`, `src/services/discord/runtime_bootstrap/boot_sigterm.rs:67`, `src/services/discord/runtime_bootstrap/deferred_restart.rs:82`, `src/services/discord/runtime_bootstrap/owner_execution.rs:194` publish via `src/services/discord/shared_state.rs` (`legacy_sigterm`, `legacy_deferred_begin`, `legacy_lease_lost`). The deferred rollback uses the same publication boundary with false only before terminal shutdown; the drive watch wakes the parked request on valid rollback. A stale rollback cannot reopen the terminal runtime. |
| Grant, RefuseGrant | `src/services/discord/queue_io/input_owner/drive.rs:311–523,525–637,683–767` (`run_pass`, `grant`, `during_grant`), `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:148–161,363–374,850–860` (`owner_drive`, `wake`), `src/services/discord/router/message_handler/intake_turn/owned_busy.rs:45–92,101–171` (busy retry grant) use the runtime's grant fence. `src/services/discord/grant_fence.rs:19–27,48–51` (`GrantGate::publish`, `GrantFence::while_running`) serialize the in-memory grant against publication; no provider I/O occurs under that lock. An already-started person-priority reorder can finish but cannot confer a new grant after shutdown. |
| ReturnGrant, Send | `src/services/discord/queue_io/input_owner/drive.rs:694–767,769–791` (`grant`, `withdraw_on_shutdown`) withdraws the same unclaimed grant when shutdown wins before return. An admitted handoff sends only while the runtime still runs. |
| Send, RefuseSend, Requeue | `src/services/discord/queue_io/input_owner/cold.rs` (`observe`, `Shutdown::admit`) checks the same grant fence after the source check and right before the effect, around the queue's first-key approval once the native owner is locked, and around the payload commit. A shutdown outranks a failed source check, so the refusal keeps the input queued. The approval commit and the payload commit both run in the mailbox actor under the fence lock, so a refused approval leaves a routine still awaiting its key; only the payload commit is permission to send. `before_key` stops checking once a key was attempted, so a started write finishes. A refusal carries the exact NotSent proof. `src/services/discord/queue_io/input_owner/effect.rs` (`run_with_owner`) decides whether the input returns to the queue before `confirm_no_first_key` stores the refusal, and stores that decision with it (`NoKeyQueueDebt::Interrupted`). The queue settles it live, or `recover_no_first_keys` does at boot, so a crash between the two commits still returns the input to the queue. A routine whose delivery closed after its approval (`routine_delivery_closed`, durable in the queue's own head) is refused for good by both, never returned; the model does not cover that routine case. The model's Send is the payload commit; a shutdown after it does not undo the admitted write. |
| Boot, Recover, Ready | `src/services/discord/router/message_handler/provider_dispatch/owner_input/native_input.rs:299–363` adopts the queue, recovers native custody, settles every attempt whose execution has ended and starts the existing boot driver/wake. `src/services/discord/queue_io/input_owner/recovery.rs:24–47` prepares the queue; its caller orders native recovery before the notice drain. `settle_restart_notices` (`native_input.rs:212–229`) runs `recover_ended` (`src/services/discord/turn_finalizer/active_supply.rs:145–152`) before it classifies the remaining Keyed attempts, so an original released with its ended execution is not announced as retained. `src/services/turn_orchestrator/native_settlement/state.rs:1714–1721,2220–2334` (`control_holds_input`, `ChannelStore::refresh_restart_notices`, `recover_no_first_keys`) tests the prior epoch, exact Keyed phase, empty receipts, no absorbed membership and no active control; the old previous-epoch abandonment still covers proven unkeyed predecessors only. |
| Recover (native retention) | `src/services/turn_orchestrator/queued_head/v2/retained.rs:162–257,722–753` (`retain_native_custody`, `reconcile_restart_keyed_notices`, `told_native_messages`, `notice_enqueued`) keeps NativeHeld, exact source identities and the unconfirmed phase. The notice batch is restricted to a human Discord original with matching nonce and exact member group in the channel ledger. Existing exact receipts take precedence, stale unqueued intents are cleared, and repeating recovery does not reset a committed notice. A late acknowledgement after exact release is a no-op. |
| Sweep | `src/services/discord/queue_io/input_owner/early_pending.rs:15–162` (`note`, `after_handoff`, `clear_left`, `sweep_boot`, `sweep_boot_outside_recovery`) resolves the early acceptance marker under the turn-view target lock (`src/services/discord/turn_view_reconciler/accept_pending.rs:118–215`). Once the retained notice is enqueued, `sweep_boot` also clears the original's marker when a started turn had already taken it over (`clear_left` with `started`, through the same retrying settlement). `src/services/turn_orchestrator/queued_head/v2/actor.rs:16–64` distinguishes Queued, Held, Unobserved and Left, including a pending owner candidate; a native-held original whose notice is enqueued is no longer Held for its marker; error, Held, Unobserved or missing mailbox preserves the marker. `src/services/discord/turn_view_reconciler/queue_repair.rs:3–38` permits the repair only for actual queued inputs. |
| Catch-up and sweep boundary | `src/services/discord/catch_up/recovery.rs:213–218,510` uses `src/services/discord/queue_io/held_sources.rs:3–31` before classification; NativeHeld stays an owed source even after enqueue (`src/services/turn_orchestrator/queued_head/v2/retained.rs:761–783`). It is not treated as tell-closed ordinary retention. The recovered-hourglass cleanup enters only after accepted recovery (`src/services/discord/reaction_cleanup.rs:7`, `src/services/discord/turn_view_reconciler/recovered.rs:5–112`). The actual DELETE is bracketed by target-lock checks of live custody. If the marker became owned during the DELETE, the existing compensation restores it. The model treats Sweep as the settled effect, not the intermediate HTTP operation. |
| Recover (`drain`), Sweep of a settled marker | The terminal receipt and its reaction debt commit together (`src/services/turn_orchestrator/native_settlement/effects_and_delivery.rs`, `EffectEvent::Ack` and `pending_reactions`), but the reaction requests run after that commit and can die with the process. `src/services/discord/turn_finalizer/active_supply.rs:56–74` (`resume_at_boot`) drains that debt after the boot progress. Before this change only another completed turn or the 60-second periodic pass (`retry_channels`) drained it. A Release after boot starts its own drain through `drive_execution`. |
| EnqueueNotice, DeliverNotice | `src/services/discord/queue_io/input_owner/notice.rs:13–121` permits a native-held original with the ordinary `unconfirmed` kind (a kind already issued by an earlier release is kept, so its outbox key does not change), posts the ordinary retained text and drains it after recovery or through the existing settled callback (`src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:351–359`). The retained notice outbox keys the provider/channel, namespace, exact original, attempt nonce and notice kind (`src/services/discord/queue_io/retained_notice.rs:85–132`). `src/services/turn_orchestrator/queued_head/v2/retained.rs:722–753` records enqueue completion but does not discharge custody. When the boot drain leaves a restart notice owed, one worker per affected channel settles ended executions and reclassifies the notice against fresh settlement evidence before retrying (`owner_input/native_input.rs:202–297`) through the same `drain`, then sweeps the marker. A stopped runtime performs no retry; a valid deferred rollback can wake it. No debt means no worker. The model counts one logical acknowledged notification, not the exact number of HTTP packets if the transport response is lost. |
| Release | Existing exact receipt/control/terminal completion in `src/services/turn_orchestrator/native_settlement/state.rs:696–751,937–1138` (AttemptPhase), `src/services/turn_orchestrator/queued_head/v2/retained.rs:259–273` (settle_native) and `src/services/discord/turn_finalizer/active_supply.rs:56–74,748–823` (boot progress) authorizes the original's normal cleanup. The model's release is not merely a successful Discord notice. |

## Checks

The model checks grant and send linearization, preserved waiting items, a
boot drain for every settled marker, no terminal
reopening and progress after a valid rollback, one B submission,
the continued NativeHeld custody of A, its acceptance marker until the notice is
enqueued and its removal afterwards, and one logical
notice restricted to the eligible previous epoch. A ledger or transport outage
is a possible permanent state; the progress rules require a runnable successor
and a reachable DB, and only require visible delivery while the transport is
reachable. Transient failures are represented by stuttering before the fair
enabled operation. Neither notice enqueue nor notification delivery is itself a
receipt, completion, or evidence of no-first-key. The model abstracts the debt-only enqueue delay (5, 10, 20, 40, then at most 60 seconds) as fair scheduling while available; that timer does not poll healthy channels or adjust the existing Discord delivery, input readiness or catch-up clocks. The isolated PG regression also restores a temporarily unavailable outbox without another input.

| Config | Expected and observed result |
|---|---|
| `ShutdownGrantCustodyBeforeGrant.cfg` | `Request → Shutdown → Grant`; fails `NoLateGrant`, `WaitingRemainsItems`. |
| `ShutdownGrantCustodyBeforeRollback.cfg` | `DeferredBegin → Shutdown → Rollback` reopens the terminal runtime and permits a late grant; fails `NoTerminalReopen`, `NoLateGrant`. |
| `ShutdownGrantCustodyBeforeSweep.cfg` | `Shutdown → Boot → Recover → Sweep` without any exact release; fails `NativeMarkerPreserved`, `KeyedExplained`. |
| `ShutdownGrantCustodyBeforeSend.cfg` | `Request → Grant → ReturnGrant → Shutdown → Send` sends after the terminal publication; fails `NoLateSend`. |
| `ShutdownGrantCustodyBeforeDisposition.cfg` | `Request → Grant → ReturnGrant → Shutdown → RefuseSend → Boot` stores the refusal without its queue decision, so boot turns the input into a resend request; fails `SuccessorProgress`. |
| `ShutdownGrantCustodyBeforeDrain.cfg` | `Release → Shutdown → Boot → Recover` leaves the settled marker without a drain; fails `BootDrainsSettledMarker`, `SettledMarkerClears`. The model omits the later turn and the 60-second pass that cleared it in production. |
| `ShutdownGrantCustodyFixed.cfg` | All ten invariants and six temporal properties pass, including the durable explanation debt and delivery conditional on transport availability. |

TLC 1.7.4 with the existing scoped checker, only these seven configs and the
registered expected rows: 7/7 matched, 0 incomplete, 22.0 s.
This is the abstract before/fixed check, not execution of Rust, a live backend,
a fake Discord server, or the provider's CLI. It does not validate notice
publication under permanent DB/transport failure or prove delivery of an
already-attempted native input; those boundaries retain custody instead.
