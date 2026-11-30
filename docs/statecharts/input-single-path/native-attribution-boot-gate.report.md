# The boot gate lets an ended execution's unsettled native record through

Model: `NativeNoKeyCustody.tla`, modes `Gate*`. Design stage: the code does not read the execution yet.
Only the gate's condition changes; the record, its outcome, notices, pins and rows stay as they are.

## Values

| Variable | Code it stands for |
|---|---|
| `life` | Ended: the hosted row is Retired, names another execution, or its archive or cleanup proves this one over, and no session of its name runs its nonce. GoneAlive, GoneUnconfirmed, GoneEnded: the row's pane is missing and `execution_end` read the provider as ProviderAlive, Unconfirmed, Ended. Live: the same execution still answers. Unread: the row, pane, session or nonce could not be read or does not say |
| `judged` | what boot read, kept for `GateBootOnly` only |
| `bootReady` | `NativeBootReady`: every boot input of the channel is settled |
| `past` | the execution's value when a start went past an unsettled record |
| `Clear` | a clear retires the execution after boot; the record keeps no outcome |

## Results (`scripts/ci/statecharts_tlc.py --base 8a8b695f84`, TLC 1.7.4): 21/21 configs PASS

| cfg | expected and actual |
|---|---|
| `GateBefore`, `GateBeforeKeyed` (today) | `EndedInputStarts` breaks: the machine input never starts |
| `Gate`, `GateKeyed`, `GateRetained` (read at each query) | `UnendedGateHolds` and `EndedInputStarts` hold |
| `GateLiveAsEnded` (Live read as Ended) | `UnendedGateHolds` breaks |
| `GateUnreadAsEnded` (Unread read as Ended) | `UnendedGateHolds` breaks |
| `GateGoneAsEnded` (a missing pane alone read as Ended) | `UnendedGateHolds` breaks |
| `GateBootOnly` (a clear after boot is not read) | `EndedInputStarts` breaks |
| the twelve earlier `NativeNoKeyCustody*` configs | unchanged |

`EndedInputStarts` promises nothing while the execution is live or unread. An execution never turns back
from Ended, so a start that reads Ended and runs a moment later is still right. The results are evidence for
the gate's contract only: that a read is right, and that a wake reaches a waiting start, are not modelled.
