------------------------------ MODULE AgyAcpFirstInput ------------------------------
CONSTANTS OwnedSnapshotAllowed, ExactEvidenceEventually

VARIABLES first, prior, phase, witness

vars == <<first, prior, phase, witness>>

Init ==
    /\ first = "active" /\ prior \in BOOLEAN
    /\ phase = "queued" /\ witness = "unverified"

EndFirst ==
    /\ first = "active"
    /\ first' \in {"Complete", "Failed"}
    /\ UNCHANGED <<prior, phase, witness>>

SettleCustody ==
    /\ first # "active" /\ prior
    /\ prior' = FALSE
    /\ UNCHANGED <<first, phase, witness>>

EstablishWitness ==
    /\ ExactEvidenceEventually /\ witness = "unverified"
    /\ witness' = "exact"
    /\ UNCHANGED <<first, prior, phase>>

GateHead ==
    /\ phase = "queued" /\ first # "active"
    /\ phase' = IF prior THEN "custodyHold" ELSE "FirstInputHold"
    /\ UNCHANGED <<first, prior, witness>>

Probe ==
    /\ phase = "FirstInputHold" /\ ~prior
    /\ phase' = IF witness # "exact" THEN "unverifiedPeer"
                ELSE IF OwnedSnapshotAllowed THEN "snapshot" ELSE "ProbeFailed"
    /\ UNCHANGED <<first, prior, witness>>

Backstop ==
    /\ (phase = "custodyHold" /\ ~prior) \/ phase \in {"ProbeFailed", "unverifiedPeer"}
    /\ phase' = "queued"
    /\ UNCHANGED <<first, prior, witness>>

VerifyResident ==
    /\ phase = "snapshot" /\ witness = "exact"
    /\ phase' = "ready"
    /\ UNCHANGED <<first, prior, witness>>

Kickoff ==
    /\ phase = "ready"
    /\ phase' = "KICKOFF"
    /\ UNCHANGED <<first, prior, witness>>

PrepareResident ==
    /\ phase = "KICKOFF" /\ witness = "exact"
    /\ phase' = "started"
    /\ UNCHANGED <<first, prior, witness>>

Next == EndFirst \/ SettleCustody \/ EstablishWitness \/ GateHead
        \/ Probe \/ Backstop \/ VerifyResident \/ Kickoff \/ PrepareResident

Spec ==
    /\ Init /\ [][Next]_vars
    /\ WF_vars(EndFirst) /\ WF_vars(SettleCustody) /\ WF_vars(EstablishWitness)
    /\ WF_vars(GateHead) /\ WF_vars(Probe) /\ WF_vars(Backstop)
    /\ WF_vars(VerifyResident) /\ WF_vars(Kickoff) /\ WF_vars(PrepareResident)

NoOwnedSnapshotDenied == phase # "ProbeFailed"

KickoffKeepsPriorCustody ==
    phase \in {"KICKOFF", "started"} => first # "active" /\ ~prior

NoStartWithoutExactWitness ==
    phase \in {"snapshot", "ready", "KICKOFF", "started"} => witness = "exact"

QueueEventuallyKicksOff ==
    (first # "active" /\ ~prior /\ witness = "exact")
        ~> (phase \in {"KICKOFF", "started"})

ExactResidentEventuallyStarts ==
    (phase = "KICKOFF" /\ witness = "exact") ~> (phase = "started")

====================================================================================
