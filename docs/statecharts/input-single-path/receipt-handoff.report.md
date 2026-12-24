# Receipt handoff across restart (#8289)

Code base: `e1ef00a08500e1e2b4e6b040bdd0446873e4ff06` (first repair) plus the second and third repairs.

The model covers where an origin-carrying execution's turns receipt meets a restart. It is a projection
of that code base: #7651 later deleted the in-flight row and its restart marks, and native settlement now
rebuilds the turn from the queue owner's file. The retry half of the report, `WatcherRetryReceipt`, went
with the watcher and its retry.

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

Rules: `NoBootHeld`, `NoRowLossWithoutReceipt`, `ReceiptEventuallySettled`.
