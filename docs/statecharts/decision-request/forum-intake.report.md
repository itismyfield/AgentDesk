# Decision forum intake

Each opinion and the first selection have separate delivery slots. The model
represents the approved text by a distinct value for each event. Reservation moves
that value from the database to the workflow. A queued original survives restart.
A restart during resolution or normalization can end the attempt before handoff.
A restart after journaling can close an uncertain write without replaying it.

`Custody` checks the pending, held and received values. `RefusalUnsent` requires
zero writes on confirmed failure. `DeliveredExactlyOnce` requires one write for
a delivery receipt. `EventuallyAccounted` allows delivery, failure and uncertain
closure under the stated fairness assumptions. Only a receipt establishes delivery.
The model abstracts the transport and cannot verify provider-side byte preservation.

TLC 1.7.4 checked `ForumIntake.cfg` with two choices, two replies and one possible
restart. It explored 5,214 distinct states and found no invariant or temporal error.
