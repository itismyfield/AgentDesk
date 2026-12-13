--------------------------- MODULE DaemonChildFence ---------------------------
EXTENDS Naturals

\* Owners of daemon child groups that share one shutdown/restart fence.
\* RunnerFenced = FALSE is the routine runner before it joined the fence.
CONSTANT RunnerFenced

Owners == {"agy", "routine_runner"}

VARIABLES closed, admitted, live, cancelled, stops, drained, drains, lateAdmit
vars == <<closed, admitted, live, cancelled, stops, drained, drains, lateAdmit>>

Fenced(o) == o = "agy" \/ RunnerFenced

Init == /\ closed = FALSE /\ admitted = {} /\ live = {} /\ cancelled = {}
        /\ stops = [o \in Owners |-> 0] /\ drained = FALSE /\ drains = 0
        /\ lateAdmit = FALSE

\* The closed check, admission and spawn run under one fence lock.
Spawn(o) == /\ o \notin live /\ o \notin admitted
            /\ Fenced(o) => ~closed
            /\ live' = live \cup {o}
            /\ admitted' = IF Fenced(o) THEN admitted \cup {o} ELSE admitted
            /\ stops' = [stops EXCEPT ![o] = 0]
            /\ lateAdmit' = (lateAdmit \/ closed)
            /\ UNCHANGED <<closed, cancelled, drained, drains>>

\* The owner stops its own group on exit, timeout or cancel.
Stop(o) == /\ o \in live
           /\ live' = live \ {o}
           /\ stops' = [stops EXCEPT ![o] = @ + 1]
           /\ UNCHANGED <<closed, admitted, cancelled, drained, drains, lateAdmit>>

\* The admission drops only after the owner stored its result.
Release(o) == /\ o \in admitted /\ o \notin live
              /\ admitted' = admitted \ {o} /\ cancelled' = cancelled \ {o}
              /\ UNCHANGED <<closed, live, stops, drained, drains, lateAdmit>>

\* shutdown() and drain_for_restart() close the fence and cancel admitted owners; callers may repeat.
Close == /\ drains < 2
         /\ closed' = TRUE /\ cancelled' = admitted /\ drained' = FALSE
         /\ UNCHANGED <<admitted, live, stops, drains, lateAdmit>>

Drain == /\ closed /\ admitted = {} /\ ~drained
         /\ drained' = TRUE /\ drains' = drains + 1
         /\ UNCHANGED <<closed, admitted, live, cancelled, stops, lateAdmit>>

Next == Close \/ Drain \/ \E o \in Owners : Spawn(o) \/ Stop(o) \/ Release(o)

Spec == /\ Init /\ [][Next]_vars
        /\ \A o \in Owners : WF_vars(Stop(o)) /\ WF_vars(Release(o))
        /\ WF_vars(Drain)

NoAdmitAfterClose == ~lateAdmit
DrainedOwnsNothing == drained => live = {}
StopOncePerGroup == \A o \in Owners : stops[o] <= 1

ClosedEventuallyStaysEmpty == closed ~> [](live = {})
ClosedEventuallyDrained == closed ~> drained
=============================================================================
