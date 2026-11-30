# The boot gate lets an ended execution's unsettled native record through

Model: `NativeNoKeyCustody.tla`, modes `Gate*`. Code: `boot_ready` (`native_restore.rs`) and
`earlier_execution` (`host_reconcile.rs`).
Only the gate's condition changes; the record, its outcome, notices, pins and rows stay as they are.

## Values

| Variable | Code it stands for |
|---|---|
| `life` Ended | a tmux record whose row names another execution, and no session of its name runs this nonce; the row's archive names this owner and nonce; or the row is gone, with no session and no marker of this nonce |
| `life` Gone* | the Pending or Bound row's pane is missing; `execution_end` read the provider as ProviderAlive (Alive), Unconfirmed, Ended |
| `life` Retired* | the Retired row read again by `RetiredEnd`: Ok (Proven), PaneUnverified or ProviderUnverified (Live), any other refusal or no endpoint (Unread) |
| `life` Superseded* | the Retired record left its row (a successor, a return or a deletion): what was kept of it, read again by `RetiredEnd` as above (Ended, Alive); it was not kept, or the read does not say (Unread) |
| `life` Live | the stored execution answers, or the session of its name runs this nonce |
| `life` Unread | the row, its archive, pane, session or marker could not be read or does not say |
| `judged` | what boot read, kept for `GateBootOnly` only |
| `bootReady` | `NativeBootReady`: every boot input of the channel is settled |
| `past` | the execution's value when a start went past an unsettled record |
| `Supersede` | `install_pending_pg` (`launch_herdr_session`) replaces a Retired record; `plan_install` does not read its provider |
| `Finish` | a superseded execution's provider exits after that, or its record reads again (`RetiredEnd::from_reads`) |
| `Clear` | a clear retires the execution after boot; the record keeps no outcome |

## Results (`scripts/ci/statecharts_tlc.py --base 839f995e57`, TLC 1.7.4): 25/25 configs PASS

| cfg | expected and actual |
|---|---|
| `GateBefore`, `GateBeforeKeyed` (today) | `EndedInputStarts` breaks: the machine input never starts |
| `Gate`, `GateKeyed`, `GateRetained` (read at each query) | `UnendedGateHolds` and `EndedInputStarts` hold |
| `GateLiveAsEnded` (Live read as Ended) | `UnendedGateHolds` breaks |
| `GateUnreadAsEnded` (Unread read as Ended) | `UnendedGateHolds` breaks |
| `GateGoneAsEnded` (a missing pane alone read as Ended) | `UnendedGateHolds` breaks |
| `GateTrustsRetired` (a Retired row taken as Ended) | `UnendedGateHolds` breaks |
| `GateTrustsSuperseded` (a successor's nonce taken as the end; the gate before its repair) | `UnendedGateHolds` breaks |
| `GateUnkeptAsEnded` (a superseded record that is not kept or not read taken as Ended) | `UnendedGateHolds` breaks |
| `GateHoldsSuperseded` (a superseded record always held) | `EndedInputStarts` breaks: the normal end blocks for good |
| `GateBootOnly` (a clear after boot is not read) | `EndedInputStarts` breaks |
| the twelve earlier `NativeNoKeyCustody*` configs | unchanged |

`EndedInputStarts` promises nothing while the execution is live or unread. An execution never turns back
from Ended, so a start that reads Ended and runs a moment later is still right. The results are evidence for
the gate's contract only: that a read is right, and that a wake reaches a waiting start, are not modelled.
