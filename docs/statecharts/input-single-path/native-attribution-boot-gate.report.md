# The boot gate lets an ended execution's unsettled native record through

Model: `NativeNoKeyCustody.tla`, modes `Gate*`. Code: `boot_ready` ([native_restore (묶음 A 기록)](https://github.com/itismyfield/AgentDesk/blob/b6f5f0a28ba37156e77c5035eb7f0cba80b88ceb/src/services/discord/turn_finalizer/native_restore.rs)) and
`earlier_execution` (`host_reconcile.rs`).
Only the gate's condition changes; the record, its outcome, notices, pins and rows stay as they are.

## Values

| Variable | Code it stands for |
|---|---|
| `life` Ended | the row names another execution and no session of its name runs this nonce; the row's archive names this owner and nonce; or the row is gone, with no session and no marker of this nonce |
| `life` Gone* | the Pending or Bound row's pane is missing; `execution_end` read the provider as ProviderAlive (Alive), Unconfirmed, Ended |
| `life` Retired* | the Retired row read again by `RetiredEnd`: Ok (Proven), PaneUnverified or ProviderUnverified (Live), any other refusal or no endpoint (Unread) |
| `life` Live | the stored execution answers, or the session of its name runs this nonce |
| `life` Unread | the row, its archive, pane, session or marker could not be read or does not say |
| `judged` | what boot read, kept for `GateBootOnly` only |
| `bootReady` | `NativeBootReady`: every boot input of the channel is settled |
| `past` | the execution's value when a start went past an unsettled record |
| `Clear` | a clear retires the execution after boot; the record keeps no outcome |

## Results (`scripts/ci/statecharts_tlc.py --base 8a8b695f84`, TLC 1.7.4): 22/22 configs PASS

| cfg | expected and actual |
|---|---|
| `GateBefore`, `GateBeforeKeyed` (today) | `EndedInputStarts` breaks: the machine input never starts |
| `Gate`, `GateKeyed`, `GateRetained` (read at each query) | `UnendedGateHolds` and `EndedInputStarts` hold |
| `GateLiveAsEnded` (Live read as Ended) | `UnendedGateHolds` breaks |
| `GateUnreadAsEnded` (Unread read as Ended) | `UnendedGateHolds` breaks |
| `GateGoneAsEnded` (a missing pane alone read as Ended) | `UnendedGateHolds` breaks |
| `GateTrustsRetired` (a Retired row taken as Ended) | `UnendedGateHolds` breaks |
| `GateBootOnly` (a clear after boot is not read) | `EndedInputStarts` breaks |
| the twelve earlier `NativeNoKeyCustody*` configs | unchanged |

`EndedInputStarts` promises nothing while the execution is live or unread. An execution never turns back
from Ended, so a start that reads Ended and runs a moment later is still right. The results are evidence for
the gate's contract only: that a read is right, and that a wake reaches a waiting start, are not modelled.
