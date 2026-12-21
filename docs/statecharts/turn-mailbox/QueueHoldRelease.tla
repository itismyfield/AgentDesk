-------------------------- MODULE QueueHoldRelease --------------------------
EXTENDS Naturals, FiniteSets
CONSTANT Wired
Sources == {"Route", "Replay", "Promotion", "Recovery", "Cancel", "Lock",
            "Lease", "TTL", "Abandon", "Workspace"}
VARIABLES held, ready, head, spare
v == <<held, ready, head, spare>>
Init == /\ held \in {s \in SUBSET Sources : Cardinality(s) \in 1..2}
        /\ head = 1 /\ ready = TRUE /\ spare = TRUE
Release(s) == /\ s \in held /\ held' = held \ {s}
              /\ ready' = (ready \/ Wired) /\ UNCHANGED <<head, spare>>
Reacquire == /\ head <= 2 /\ "Lock" \notin held /\ spare
             /\ held' = held \cup {"Lock"} /\ spare' = FALSE
             /\ UNCHANGED <<head, ready>>
Run == /\ ready /\ head <= 2
       /\ IF held = {} THEN /\ head' = head + 1
                              /\ ready' = (head' <= 2)
                           ELSE /\ UNCHANGED head /\ ready' = FALSE
       /\ UNCHANGED <<held, spare>>
Next == Run \/ Reacquire \/ (\E s \in Sources : Release(s))
Spec == Init /\ [][Next]_v /\ WF_v(Run) /\ (\A s \in Sources : WF_v(Release(s)))
Drained == <>(head = 3)
=============================================================================
