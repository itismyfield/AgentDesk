--------------------------- MODULE AgyPrintOwnership ---------------------------
EXTENDS Naturals

VARIABLES generation, phase, record, live, requests, confirmed
vars == <<generation, phase, record, live, requests, confirmed>>

\* Each local generation can record one group. Controls stand for another
\* node, an unselected runtime root, and an unmarked process group.
Local == 0..1
Controls == 2..4
Groups == Local \cup Controls
Empty == "empty"

Init == /\ generation = 0 /\ phase = "boot" /\ record = Empty
        /\ live = Controls /\ requests = {} /\ confirmed = FALSE

Accept == /\ phase = "boot" /\ record = Empty /\ phase' = "accepting"
          /\ UNCHANGED <<generation, record, live, requests, confirmed>>
Record == /\ phase = "accepting" /\ record = Empty /\ record' = generation
          /\ UNCHANGED <<generation, phase, live, requests, confirmed>>
Spawn == /\ phase = "accepting" /\ record = generation /\ ~confirmed
         /\ generation \notin requests /\ live' = live \cup {generation}
         /\ UNCHANGED <<generation, phase, record, requests, confirmed>>
Crash == /\ generation = 0 /\ phase = "accepting" /\ phase' = "crashed"
         /\ UNCHANGED <<generation, record, live, requests, confirmed>>
Boot == /\ phase = "crashed" /\ generation' = 1 /\ phase' = "boot"
        /\ UNCHANGED <<record, live, requests, confirmed>>

Request(target) ==
    /\ target = record /\ target \in live
    /\ \/ phase = "boot" /\ record # generation
       \/ phase = "accepting" /\ record = generation
    /\ requests' = requests \cup {target}
    /\ UNCHANGED <<generation, phase, record, live, confirmed>>
GroupExits == /\ record \in live \cap requests /\ live' = live \ {record}
              /\ UNCHANGED <<generation, phase, record, requests, confirmed>>
Confirm == /\ phase \in {"boot", "accepting"} /\ record # Empty /\ record \notin live
           /\ confirmed' = TRUE /\ UNCHANGED <<generation, phase, record, live, requests>>
Retire == /\ confirmed /\ record' = Empty /\ confirmed' = FALSE
          /\ UNCHANGED <<generation, phase, live, requests>>
Hold == /\ phase = "boot" /\ record # Empty /\ ~confirmed /\ phase' = "held"
        /\ UNCHANGED <<generation, record, live, requests, confirmed>>

Next == Accept \/ Record \/ Spawn \/ Crash \/ Boot \/ Hold
        \/ (\E target \in Groups : Request(target)) \/ GroupExits \/ Confirm \/ Retire
Spec == Init /\ [][Next]_vars

NoOldGroupAtIntake == phase = "accepting" => (live \cap Local) \subseteq {generation}
NoForeignSignal == requests \cap Controls = {}
LiveGroupHasRecord == live \cap Local \subseteq {record}
=============================================================================
