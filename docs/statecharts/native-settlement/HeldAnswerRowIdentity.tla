---- MODULE HeldAnswerRowIdentity ----
CONSTANTS Fix, Foreign

VARIABLES phase, rowPath, lease
vars == <<phase, rowPath, lease>>

TypeOK ==
    /\ phase \in {"answered", "held", "pinned"}
    /\ rowPath \in {"bound", "canonical"}
    /\ lease \in {"held", "free"}

Init ==
    /\ phase = "answered"
    /\ rowPath = "bound"
    /\ lease = "held"

Admitted == ~Foreign /\ rowPath = "bound"

Hold ==
    /\ phase = "answered"
    /\ phase' = "held"
    /\ UNCHANGED <<rowPath, lease>>

Pin ==
    /\ phase = "held"
    /\ phase' = "pinned"
    /\ rowPath' = IF Fix THEN rowPath ELSE "canonical"
    /\ UNCHANGED lease

Release ==
    /\ phase = "pinned"
    /\ lease = "held"
    /\ Admitted
    /\ lease' = "free"
    /\ UNCHANGED <<phase, rowPath>>

Next == Hold \/ Pin \/ Release

Spec == Init /\ [][Next]_vars /\ WF_vars(Hold) /\ WF_vars(Pin) /\ WF_vars(Release)

ForeignNeverReleased == Foreign => lease = "held"

RowNamesTicketSource == phase = "pinned" => rowPath = "bound"

OwnLeaseReleased == ~Foreign => <>(lease = "free")
====
