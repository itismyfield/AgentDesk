# Receipt handoff across restart and same-id retry (#8289)
<!-- doc-path-refs: removed src/services/discord/turn_bridge/recovery_text.rs -->

Code base: `e1ef00a08500e1e2b4e6b040bdd0446873e4ff06` (first repair) plus the second and third repairs.

Two small models cover where an origin-carrying execution's turns receipt meets another owner.

## NativeReceiptRestart

A native completion whose receipt commit failed keeps its row marked (`terminal_receipt`). A
graceful shutdown then runs `inflight::mark_restart_mode_blocking`, and the next boot runs
`BootInputs::prepare`, the boot reaper and `BootInputs::restore` before the runtime starts.
The native result may also land after shutdown already marked the row DrainRestart (`Complete`
from `Stopped`), committing the receipt or stamping it while PG is down.

| Config | Result |
|---|---|
| `NativeReceiptRestartBefore` | RED as expected: `NoBootHeld` (the marked row gets DrainRestart, so the native CAS refuses it after PG returns; a boot while PG is still down fails on the pending receipt) and `ReceiptEventuallySettled` |
| `NativeReceiptRestartFixed` | The journal freezes the consumed originals. Discord completion requires the committed PG receipt. A restart between PUT and ACK preserves the visible set. Pending effects never block the next input. |
| `NativeReceiptRestartMarkerStrict` | RED as expected (second repair's code): `NoBootHeld` (marker first, then the native result commits the receipt; the next boot's CAS still refuses the marked row: "native boot row CAS deferred") and `ReceiptEventuallySettled` |

## WatcherRetryReceipt

A watcher stale-resume schedules a retry with the original message id, and the watcher-death
cleanup (`tmux_restart_handoff (T3 이전)::start_restart_handoff_from_state`) removes the dead row.
Receipts keep the first terminal and merge origins (`db/turns.rs::record_turn_receipt`).

| Config | Result |
|---|---|
| `WatcherRetryReceiptBefore` | RED as expected: `NoFailedAfterRetrySuccess` (cleanup commits failed before the retry runs) |
| `WatcherRetryReceiptFixed` | GREEN: the stale-resume branch carries the origins onto the execution row first ([T3 이전 pre emit guard](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/pre_emit_guard.rs)), cleanup leaves a carried execution's terminal to the retry, and a refused retry fails it once (`recovery_text.rs::auto_retry_with_history`) |
| `WatcherRetryReceiptFixedCarryLost` | RED, known gap: when the carry write itself fails, cleanup cannot see the retry owner and commits failed first |

Rules: `NoBootHeld`, `NoRowLossWithoutReceipt`, `ReceiptEventuallySettled`,
`NoFailedAfterRetrySuccess`, `AtMostOneCard`, `CardEventuallyPublished`.
