----------------------- MODULE CatchUpRefusedInput -----------------------
CONSTANTS RecordRefusal, RecordHeld
VARIABLES kind, phase, posted, settled, queued
vars == <<kind, phase, posted, settled, queued>>

Init == /\ kind \in {"permanent", "held"} /\ phase = "arrived"
        /\ posted = FALSE /\ settled = FALSE /\ queued = FALSE

Notice == /\ phase = "arrived" /\ phase' = "noticed"
          /\ posted' \in BOOLEAN
          /\ UNCHANGED <<kind, settled, queued>>

Record == /\ phase = "noticed" /\ phase' = "recorded"
          /\ settled' \in IF posted /\ ((kind = "permanent" /\ RecordRefusal)
                                        \/ (kind = "held" /\ RecordHeld))
                          THEN {TRUE} ELSE {FALSE}
          /\ UNCHANGED <<kind, posted, queued>>

RecordFails == /\ phase = "noticed" /\ kind = "permanent" /\ RecordRefusal /\ posted
               /\ phase' = "unrecorded"
               /\ UNCHANGED <<kind, posted, settled, queued>>

Scan == /\ phase \in {"recorded", "unrecorded"} /\ queued' = ~settled
        /\ phase' = IF phase = "recorded" THEN "scanned" ELSE "scannedUnrecorded"
        /\ UNCHANGED <<kind, posted, settled>>

Next == Notice \/ Record \/ RecordFails \/ Scan
        \/ (phase \in {"scanned", "scannedUnrecorded"} /\ UNCHANGED vars)
Spec == Init /\ [][Next]_vars

ToldRefusalStaysClosed == (phase = "scanned" /\ kind = "permanent" /\ posted) => ~queued
HeldInputReturns == (phase = "scanned" /\ kind = "held") => queued
UntoldOrUnrecordedReturns ==
    (phase = "scannedUnrecorded" \/ (phase = "scanned" /\ ~posted)) => queued
=============================================================================
