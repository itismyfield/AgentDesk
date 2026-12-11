# Conditional routine runs

Code SHA `055f354cc0af11c5658a3eaf5d4263eb267c46ce`.

[`RoutineRunConditional.cfg`](RoutineRunConditional.cfg) selects the conditional trigger projection of [`RoutineRun.tla`](RoutineRun.tla). The model explores two arbitrary detection hashes, both one-shot settings, optional gating, and the clock advancing while a run is active.

| Invariant | Contract |
| --- | --- |
| `SameHashOpensOnce` | Each hash opens at most one turn across a different detection, checkpoint replacement, failed launch, or restart. |
| `NoTurnAfterExpiry` | All turn handoffs occur strictly before the deadline. |
| `OneShotOpensOnce` | At most one turn opens across both hashes when one-shot mode is enabled. |
| `ConditionalFailuresCapped` | The check stops after three consecutive failures until an operator resets it. |
| `ConditionalGateAllowsOpen` | Only a positive verdict or an omitted gate reaches admission. |

`ConditionalReserve` models the transaction in `store/conditional.rs`. Script settlement and PATCH affect the script payload independently, and restart preserves the reservation. `ConditionalOpen` models handing the turn to the executor at the start boundary. Provider delivery and completion after handoff are covered by the other routine-run projections. The existing check-window projection covers KST windows and quiet-period settlement.

The scoped GCP TLC run selected one config. All five invariants passed in 2.3 seconds with `STEP_RC=0` on `46f7fab181560c153e94d3f68059da41e888f8f8`.
