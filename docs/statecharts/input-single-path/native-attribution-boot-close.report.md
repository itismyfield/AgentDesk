# Boot closes an earlier execution's unsettled native record

Model: `NativeNoKeyCustody.tla`, extended with one boot action (`BootClose`) and the environment it needs
(`End`, `Age`, `Prove`, `OpenIntake`, `Reboot`). Design stage: the code does not have the action yet.

## Values

| Variable | Code it stands for |
|---|---|
| `life` | Live: the hosted row holds this execution, or its session is present. Ended: Retired, superseded, pane gone, and no session of its name. Unsure: a session of its name runs another spawn, or the record names no execution |
| `aged` | the record's first custody copy is at least a day old |
| `anyKey` | `extra.any_key`: only such a record can still be proven by O (`native_supply.rs` `offer_input`) |
| `seal` | the stored outcome: none, closed at boot, closed while live (must not happen), proven by O |
| `atBoot` | `prepare_native_boot` has not returned, so no intake surface of this runtime is open |
| `bootReady` | `NativeBootReady`: every boot input of the channel is settled |
| `notice` | enqueued unverified-close notices; a retained input is told by the queue owner instead |
| `reruns` | times a close put an input back to run again |

## Results (`scripts/ci/statecharts_tlc.py --base 8a8b695f84`, TLC 1.7.4): 20/20 configs PASS

| cfg | expected and actual |
|---|---|
| `OrphanBefore`, `OrphanBeforeKeyed` (today) | `OrphanInputStarts` breaks: every boot registers the record again and the machine input never starts |
| `BootClose`, `BootCloseKeyed`, `BootCloseRetained` | every invariant and `OrphanInputStarts` hold |
| `CloseLive` (ignores the execution) | `LiveRecordKept` breaks |
| `CloseForget` (outcome and notice key not durable) | `CloseToldOnce` breaks |
| `CloseResend` (close returns the original to the queue) | `InputRunsOnce` breaks |
| the twelve earlier `NativeNoKeyCustody*` configs | unchanged |

`OrphanInputStarts` promises nothing while the execution is live: such a record waits for O's proof or its end.
The promise needs a later boot (`WF(Reboot)`); nothing closes a record between boots.
`StartNext` is strongly fair because a boot may interrupt it again and again.
