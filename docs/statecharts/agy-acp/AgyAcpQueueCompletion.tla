------------------------------ MODULE AgyAcpQueueCompletion ------------------------------
VARIABLES agentUp, stable, readable, journal, probe,
          wake, origin, head, reserved, successor, evidence

vars == <<agentUp, stable, readable, journal, probe,
          wake, origin, head, reserved, successor, evidence>>

Init ==
    /\ agentUp = TRUE
    /\ stable = FALSE /\ readable \in BOOLEAN
    /\ journal = "QueueDue" /\ probe = "closed" /\ wake = FALSE
    /\ origin \in BOOLEAN
    /\ head = IF origin THEN "waiting" ELSE "absent"
    /\ reserved = FALSE /\ successor = "idle" /\ evidence = "none"

Crash ==
    /\ agentUp /\ ~stable /\ agentUp' = FALSE
    /\ probe' = "closed" /\ wake' = FALSE /\ reserved' = FALSE
    /\ UNCHANGED <<stable, readable, journal, origin, head, successor, evidence>>

Boot ==
    /\ ~agentUp /\ agentUp' = TRUE
    /\ UNCHANGED <<stable, readable, journal, probe, wake, origin, head, reserved, successor, evidence>>

Stabilize ==
    /\ ~stable /\ stable' = TRUE /\ readable' = TRUE
    /\ UNCHANGED <<agentUp, journal, probe, wake, origin, head, reserved, successor, evidence>>

ReopenAtStage ==
    /\ agentUp /\ journal = "QueueDue" /\ probe = "closed"
    /\ probe' = "due"
    /\ UNCHANGED <<agentUp, stable, readable, journal, wake, origin, head, reserved, successor, evidence>>

ScheduleWake ==
    /\ agentUp /\ probe = "due"
    /\ probe' = "scheduled" /\ wake' = TRUE
    /\ UNCHANGED <<agentUp, stable, readable, journal, origin, head, reserved, successor, evidence>>

PersistHandoff ==
    /\ agentUp /\ wake /\ readable /\ head = "waiting" /\ successor = "idle"
    /\ head' = "handedOff" /\ reserved' = TRUE /\ wake' = FALSE
    /\ UNCHANGED <<agentUp, stable, readable, journal, probe, origin, successor, evidence>>

RestoreHandoff ==
    /\ agentUp /\ wake /\ readable /\ head = "handedOff" /\ ~reserved
    /\ reserved' = TRUE /\ wake' = FALSE
    /\ UNCHANGED <<agentUp, stable, readable, journal, probe, origin, head, successor, evidence>>

AcceptHandoff ==
    /\ agentUp /\ head = "handedOff" /\ reserved
    /\ head' = "accepted" /\ successor' = "head" /\ reserved' = FALSE
    /\ UNCHANGED <<agentUp, stable, readable, journal, probe, wake, origin, evidence>>

JudgeHead ==
    /\ agentUp /\ probe = "scheduled"
    /\ probe' = CASE ~readable \/ head = "waiting" \/ (head = "handedOff" /\ ~reserved) -> "held"
                  [] head = "handedOff" -> "DurableHandoff"
                  [] OTHER -> "CheckedEmpty"
    /\ UNCHANGED <<agentUp, stable, readable, journal, wake, origin, head, reserved, successor, evidence>>

RetryWake ==
    /\ agentUp /\ probe = "held" /\ probe' = "due"
    /\ UNCHANGED <<agentUp, stable, readable, journal, wake, origin, head, reserved, successor, evidence>>

Complete ==
    /\ agentUp /\ probe \in {"CheckedEmpty", "DurableHandoff"}
    /\ journal' = "Complete" /\ evidence' = probe /\ probe' = "closed"
    /\ UNCHANGED <<agentUp, stable, readable, wake, origin, head, reserved, successor>>

Next == Crash \/ Boot \/ Stabilize \/ ReopenAtStage \/ ScheduleWake
        \/ PersistHandoff \/ RestoreHandoff \/ AcceptHandoff
        \/ JudgeHead \/ RetryWake \/ Complete

Fairness ==
    /\ WF_vars(Boot) /\ WF_vars(Stabilize) /\ WF_vars(ReopenAtStage)
    /\ WF_vars(ScheduleWake) /\ WF_vars(PersistHandoff) /\ WF_vars(RestoreHandoff)
    /\ WF_vars(JudgeHead) /\ WF_vars(RetryWake) /\ WF_vars(Complete)

Spec == Init /\ [][Next]_vars /\ Fairness

CompleteNeedsQueueEvidence == journal = "Complete" =>
    \/ evidence = "CheckedEmpty" /\ head \in {"absent", "accepted"}
    \/ evidence = "DurableHandoff" /\ head \in {"handedOff", "accepted"}
NoMissingOrigin == origin => head \in {"waiting", "handedOff", "accepted"}
NoSuccessorMutation == successor = IF head = "accepted" THEN "head" ELSE "idle"
QueueWakeProgress == stable ~> (journal = "Complete" /\ head # "waiting")
CutoverDropInit ==
    /\ Init /\ origin
CutoverEnroll ==
    /\ agentUp /\ head = "waiting"
    /\ head' = "member"
    /\ UNCHANGED <<agentUp, stable, readable, journal, probe, wake, origin, reserved, successor, evidence>>
CutoverWaitingDrop ==
    /\ agentUp /\ head = "waiting"
    /\ head' = "dropped" /\ evidence' = "dropReceipt"
    /\ UNCHANGED <<agentUp, stable, readable, journal, probe, wake, origin, reserved, successor>>
CutoverConsume ==
    /\ agentUp /\ head = "member"
    /\ head' = "covered" /\ evidence' = "episodeReceipt"
    /\ UNCHANGED <<agentUp, stable, readable, journal, probe, wake, origin, reserved, successor>>
CutoverDropSpec ==
    CutoverDropInit /\ [][CutoverEnroll \/ CutoverWaitingDrop \/ CutoverConsume \/ Crash \/ Boot]_vars
CutoverMemberCannotDrop ==
    /\ head = "dropped" => evidence = "dropReceipt"
    /\ head \in {"member", "covered"} => evidence # "dropReceipt"
    /\ head = "covered" => evidence = "episodeReceipt"

==============================================================================
