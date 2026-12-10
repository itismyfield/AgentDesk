------------------------------ MODULE AgyAcpRelay ------------------------------
\* The recorded relay owns the provider pipes. AgentDesk only holds a connection.
VARIABLES agentUp, endpoint, connection, stable, readable, journal, probe,
          wake, origin, head, reserved, successor, evidence

vars == <<agentUp, endpoint, connection, stable, readable, journal, probe,
          wake, origin, head, reserved, successor, evidence>>

queue == <<stable, readable, journal, probe, wake, origin, head, reserved, successor, evidence>>

Init ==
    /\ agentUp = TRUE
    /\ endpoint = "none"
    /\ connection = "detached"
    /\ stable = FALSE /\ readable \in BOOLEAN
    /\ journal = "QueueDue" /\ probe = "closed" /\ wake = FALSE
    /\ origin \in BOOLEAN
    /\ head = IF origin THEN "waiting" ELSE "absent"
    /\ reserved = FALSE /\ successor = "idle" /\ evidence = "none"

\* The client may discover a pane endpoint serving either execution.
Discover ==
    /\ agentUp /\ endpoint = "none"
    /\ endpoint' \in {"planned", "foreign"}
    /\ UNCHANGED <<agentUp, connection, queue>>

\* RelayLaunch::attach and State::attach check the execution header.
Attach ==
    /\ agentUp /\ endpoint # "none" /\ connection = "detached"
    /\ connection' = IF endpoint = "planned" THEN "attached" ELSE "held"
    /\ UNCHANGED <<agentUp, endpoint, queue>>

Crash ==
    /\ agentUp /\ ~stable /\ agentUp' = FALSE
    /\ connection' = "detached"
    /\ probe' = "closed" /\ wake' = FALSE /\ reserved' = FALSE
    /\ UNCHANGED <<endpoint, stable, readable, journal, origin, head, successor, evidence>>

Boot ==
    /\ ~agentUp /\ agentUp' = TRUE
    /\ UNCHANGED <<endpoint, connection, queue>>

Stabilize ==
    /\ ~stable /\ stable' = TRUE /\ readable' = TRUE
    /\ UNCHANGED <<agentUp, endpoint, connection, journal, probe, wake, origin, head, reserved, successor, evidence>>

ReopenAtStage ==
    /\ agentUp /\ journal = "QueueDue" /\ probe = "closed"
    /\ probe' = "due"
    /\ UNCHANGED <<agentUp, endpoint, connection, stable, readable, journal, wake, origin, head, reserved, successor, evidence>>

ScheduleWake ==
    /\ agentUp /\ probe = "due"
    /\ probe' = "scheduled" /\ wake' = TRUE
    /\ UNCHANGED <<agentUp, endpoint, connection, stable, readable, journal, origin, head, reserved, successor, evidence>>

PersistHandoff ==
    /\ agentUp /\ wake /\ readable /\ head = "waiting" /\ successor = "idle"
    /\ head' = "handedOff" /\ reserved' = TRUE /\ wake' = FALSE
    /\ UNCHANGED <<agentUp, endpoint, connection, stable, readable, journal, probe, origin, successor, evidence>>

RestoreHandoff ==
    /\ agentUp /\ wake /\ readable /\ head = "handedOff" /\ ~reserved
    /\ reserved' = TRUE /\ wake' = FALSE
    /\ UNCHANGED <<agentUp, endpoint, connection, stable, readable, journal, probe, origin, head, successor, evidence>>

AcceptHandoff ==
    /\ agentUp /\ head = "handedOff" /\ reserved
    /\ head' = "accepted" /\ successor' = "head" /\ reserved' = FALSE
    /\ UNCHANGED <<agentUp, endpoint, connection, stable, readable, journal, probe, origin, evidence>>
    /\ UNCHANGED wake

JudgeHead ==
    /\ agentUp /\ probe = "scheduled"
    /\ probe' = CASE ~readable \/ head = "waiting" \/ (head = "handedOff" /\ ~reserved) -> "held"
                  [] head = "handedOff" -> "DurableHandoff"
                  [] OTHER -> "CheckedEmpty"
    /\ UNCHANGED <<agentUp, endpoint, connection, stable, readable, journal, wake, origin, head, reserved, successor, evidence>>

RetryWake ==
    /\ agentUp /\ probe = "held" /\ probe' = "due"
    /\ UNCHANGED <<agentUp, endpoint, connection, stable, readable, journal, wake, origin, head, reserved, successor, evidence>>

Complete ==
    /\ agentUp /\ probe \in {"CheckedEmpty", "DurableHandoff"}
    /\ journal' = "Complete" /\ evidence' = probe /\ probe' = "closed"
    /\ UNCHANGED <<agentUp, endpoint, connection, stable, readable, wake, origin, head, reserved, successor>>

Common == Discover \/ Attach \/ Crash \/ Boot \/ Stabilize \/ ReopenAtStage \/ ScheduleWake
          \/ PersistHandoff \/ RestoreHandoff \/ AcceptHandoff
Next == Common \/ JudgeHead \/ RetryWake \/ Complete

CommonFairness ==
    /\ WF_vars(Boot) /\ WF_vars(Stabilize) /\ WF_vars(ReopenAtStage)
    /\ WF_vars(ScheduleWake) /\ WF_vars(PersistHandoff) /\ WF_vars(RestoreHandoff)

Spec == Init /\ [][Next]_vars /\ CommonFairness
        /\ WF_vars(JudgeHead) /\ WF_vars(RetryWake) /\ WF_vars(Complete)

RelayAttachesOwnExecution == connection = "attached" => endpoint = "planned"
CompleteNeedsQueueEvidence == journal = "Complete" =>
    \/ evidence = "CheckedEmpty" /\ head \in {"absent", "accepted"}
    \/ evidence = "DurableHandoff" /\ head \in {"handedOff", "accepted"}
NoMissingOrigin == origin => head \in {"waiting", "handedOff", "accepted"}
NoSuccessorMutation == successor = IF head = "accepted" THEN "head" ELSE "idle"
QueueWakeProgress == stable ~> (journal = "Complete" /\ head # "waiting")
==============================================================================
