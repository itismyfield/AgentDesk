# Conditional routine runs

[`RoutineRunConditional.cfg`](RoutineRunConditional.cfg) selects the conditional trigger projection of [`RoutineRun.tla`](RoutineRun.tla). The model explores two arbitrary detection hashes, both one-shot settings, optional gating, and the clock advancing while a run is active.

| Invariant | Contract |
| --- | --- |
| `SameHashOpensOnce` | Each hash opens at most one turn across a different detection, checkpoint replacement, failed launch, or restart. |
| `NoTurnAfterExpiry` | All turn handoffs occur strictly before the deadline. |
| `OneShotOpensOnce` | At most one turn opens across both hashes when one-shot mode is enabled. |
| `ConditionalFailuresCapped` | The check stops after three consecutive failures until an operator resets it. |
| `ConditionalGateAllowsOpen` | Only a positive verdict or an omitted gate reaches admission. |
| `NoLateAdmission` | A new owner admission must precede expiry, including recovery from a pending intent. |
| `ConsumptionRequiresTurn` | The set of confirmed hashes equals the set of opened turns. A one-shot is consumed exactly when it has opened a turn. |

`ConditionalReserve` pins the proposed detection on the current run. `ConditionalRestart` preserves the pending ticket for recovery. `ConditionalAdmit` accepts it into the queue. Refusal or withdrawal before dispatch leaves both the hash and the one-shot available. `ConditionalOpen` models the confirmed start, including the owner attempt that the observer can bind. The model treats an unresolved delivery as outstanding until a definitive result. It does not model the duration of that uncertainty.

The scoped TLC check of `RoutineRunConditional.cfg` passed all seven invariants in 2.0 seconds with `STEP_RC=0`.
