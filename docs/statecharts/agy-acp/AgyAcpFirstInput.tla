------------------------------ MODULE AgyAcpFirstInput ------------------------------
CONSTANTS TranscriptOnlyGate, ExactEvidenceEventually

VARIABLES route, first, prior, phase, witness

vars == <<route, first, prior, phase, witness>>

Init ==
    /\ route \in {"transcript", "recorded"}
    /\ first = "active" /\ prior \in BOOLEAN
    /\ phase = "queued" /\ witness = "unverified"

EndFirst ==
    /\ first = "active"
    /\ first' \in {"Complete", "Failed"}
    /\ UNCHANGED <<route, prior, phase, witness>>

SettleCustody ==
    /\ first # "active" /\ prior
    /\ prior' = FALSE
    /\ UNCHANGED <<route, first, phase, witness>>

EstablishWitness ==
    /\ ExactEvidenceEventually /\ witness = "unverified"
    /\ witness' = "exact"
    /\ UNCHANGED <<route, first, prior, phase>>

NeedsTranscriptAttach == ~TranscriptOnlyGate \/ route = "transcript"

GateHead ==
    /\ phase = "queued" /\ first # "active"
    /\ phase' = IF prior THEN "custodyHold"
                ELSE IF NeedsTranscriptAttach THEN "FirstInputHold" ELSE "ready"
    /\ UNCHANGED <<route, first, prior, witness>>

Attach ==
    /\ phase = "FirstInputHold" /\ ~prior
    /\ phase' = IF route = "transcript" /\ witness = "exact" THEN "ready" ELSE "ProbeFailed"
    /\ UNCHANGED <<route, first, prior, witness>>

Backstop ==
    /\ (phase = "custodyHold" /\ ~prior) \/ phase = "ProbeFailed"
    /\ phase' = "queued"
    /\ UNCHANGED <<route, first, prior, witness>>

Kickoff ==
    /\ phase = "ready"
    /\ phase' = "KICKOFF"
    /\ UNCHANGED <<route, first, prior, witness>>

PrepareResident ==
    /\ phase = "KICKOFF" /\ witness = "exact"
    /\ phase' = "started"
    /\ UNCHANGED <<route, first, prior, witness>>

Next == EndFirst \/ SettleCustody \/ EstablishWitness \/ GateHead
        \/ Attach \/ Backstop \/ Kickoff \/ PrepareResident

Spec ==
    /\ Init /\ [][Next]_vars
    /\ WF_vars(EndFirst) /\ WF_vars(SettleCustody) /\ WF_vars(EstablishWitness)
    /\ WF_vars(GateHead) /\ WF_vars(Attach) /\ WF_vars(Backstop)
    /\ WF_vars(Kickoff) /\ WF_vars(PrepareResident)

NoRestartHoldForSettledRecorded ==
    route = "recorded" /\ first # "active" /\ ~prior =>
        phase \notin {"FirstInputHold", "ProbeFailed"}

KickoffKeepsPriorCustody ==
    phase \in {"KICKOFF", "started"} => first # "active" /\ ~prior

NoStartWithoutExactWitness == phase = "started" => witness = "exact"

QueueEventuallyKicksOff ==
    (first # "active" /\ ~prior /\ (route = "recorded" \/ witness = "exact"))
        ~> (phase \in {"KICKOFF", "started"})

ExactResidentEventuallyStarts ==
    (phase = "KICKOFF" /\ witness = "exact") ~> (phase = "started")

====================================================================================
