------------------------------ MODULE AgyAcpQueueCompletion ------------------------------
VARIABLES agentUp, stable, readable, aligned, journal, probe,
          wake, origin, head, reserved, successor, evidence

vars == <<agentUp, stable, readable, aligned, journal, probe,
          wake, origin, head, reserved, successor, evidence>>

Init ==
    /\ agentUp = TRUE
    /\ stable = FALSE /\ readable \in BOOLEAN /\ aligned \in BOOLEAN
    /\ journal = "QueueDue" /\ probe = "closed" /\ wake = FALSE
    /\ origin \in BOOLEAN
    /\ head = IF origin THEN "waiting" ELSE "absent"
    /\ reserved = FALSE /\ successor = "idle" /\ evidence = "none"

Utility(policy) == policy \in {"utilityBefore", "utilityRead"}

Crash ==
    /\ agentUp /\ ~stable /\ agentUp' = FALSE /\ aligned' = FALSE
    /\ probe' = "closed" /\ wake' = FALSE /\ reserved' = FALSE
    /\ UNCHANGED <<stable, readable, journal, origin, head, successor, evidence>>

Boot ==
    /\ ~agentUp /\ agentUp' = TRUE
    /\ UNCHANGED <<stable, readable, aligned, journal, probe, wake, origin, head, reserved, successor, evidence>>

Stabilize ==
    /\ ~stable /\ stable' = TRUE /\ readable' = TRUE
    /\ UNCHANGED <<agentUp, aligned, journal, probe, wake, origin, head, reserved, successor, evidence>>

RestoreProviderFront(policy) ==
    /\ ~Utility(policy) /\ agentUp /\ readable /\ ~aligned
    /\ aligned' = TRUE
    /\ UNCHANGED <<agentUp, stable, readable, journal, probe, wake, origin, head, reserved, successor, evidence>>

ReopenAtStage ==
    /\ agentUp /\ journal = "QueueDue" /\ probe = "closed"
    /\ probe' = "due"
    /\ UNCHANGED <<agentUp, stable, readable, aligned, journal, wake, origin, head, reserved, successor, evidence>>

ScheduleWake(policy) ==
    /\ agentUp /\ probe = "due"
    /\ probe' = "scheduled" /\ wake' = TRUE
    /\ aligned' = IF policy = "utilityRead" THEN readable ELSE aligned
    /\ UNCHANGED <<agentUp, stable, readable, journal, origin, head, reserved, successor, evidence>>

Backstop ==
    /\ agentUp /\ readable /\ journal = "Complete"
    /\ head \in {"waiting", "handedOff"} /\ ~reserved /\ ~wake
    /\ wake' = TRUE
    /\ UNCHANGED <<agentUp, stable, readable, aligned, journal, probe, origin, head, reserved, successor, evidence>>

PersistHandoff ==
    /\ agentUp /\ wake /\ readable /\ aligned /\ head = "waiting" /\ successor = "idle"
    /\ head' = "handedOff" /\ reserved' = TRUE /\ wake' = FALSE
    /\ UNCHANGED <<agentUp, stable, readable, aligned, journal, probe, origin, successor, evidence>>

RestoreHandoff ==
    /\ agentUp /\ wake /\ readable /\ aligned /\ head = "handedOff" /\ ~reserved
    /\ reserved' = TRUE /\ wake' = FALSE
    /\ UNCHANGED <<agentUp, stable, readable, aligned, journal, probe, origin, head, successor, evidence>>

RefuseUnsettled ==
    /\ agentUp /\ head = "handedOff" /\ reserved /\ journal = "QueueDue"
    /\ head' = "waiting" /\ reserved' = FALSE
    /\ UNCHANGED <<agentUp, stable, readable, aligned, journal, probe, wake, origin, successor, evidence>>

AcceptHandoff ==
    /\ agentUp /\ head = "handedOff" /\ reserved /\ journal = "Complete"
    /\ head' = "accepted" /\ successor' = "head" /\ reserved' = FALSE
    /\ UNCHANGED <<agentUp, stable, readable, aligned, journal, probe, wake, origin, evidence>>

JudgeHead(policy) ==
    /\ agentUp /\ probe = "scheduled"
    /\ probe' = CASE policy = "skip" -> "unchecked"
                  [] ~readable \/ ~aligned \/ (head = "handedOff" /\ ~reserved) -> "held"
                  [] head = "waiting" /\ policy = "before" -> "held"
                  [] head \in {"waiting", "handedOff"} -> "DurableHandoff"
                  [] OTHER -> "CheckedEmpty"
    /\ UNCHANGED <<agentUp, stable, readable, aligned, journal, wake, origin, head, reserved, successor, evidence>>

RetryWake ==
    /\ agentUp /\ probe = "held" /\ probe' = "due"
    /\ UNCHANGED <<agentUp, stable, readable, aligned, journal, wake, origin, head, reserved, successor, evidence>>

Complete ==
    /\ agentUp /\ probe \in {"CheckedEmpty", "DurableHandoff", "unchecked"}
    /\ journal' = "Complete" /\ evidence' = probe /\ probe' = "closed"
    /\ UNCHANGED <<agentUp, stable, readable, aligned, wake, origin, head, reserved, successor>>

Next(policy) ==
    \/ (Crash /\ (~Utility(policy) \/ journal = "QueueDue"))
    \/ Boot \/ Stabilize \/ RestoreProviderFront(policy) \/ ReopenAtStage \/ ScheduleWake(policy) \/ Backstop
    \/ PersistHandoff \/ RestoreHandoff \/ RefuseUnsettled \/ AcceptHandoff
    \/ JudgeHead(policy) \/ RetryWake \/ Complete

Fairness(policy) ==
    /\ WF_vars(Boot) /\ WF_vars(Stabilize) /\ WF_vars(RestoreProviderFront(policy)) /\ WF_vars(ReopenAtStage)
    /\ WF_vars(ScheduleWake(policy)) /\ WF_vars(PersistHandoff) /\ WF_vars(RestoreHandoff)
    /\ WF_vars(RefuseUnsettled) /\ WF_vars(AcceptHandoff) /\ WF_vars(Backstop)
    /\ WF_vars(JudgeHead(policy)) /\ WF_vars(RetryWake) /\ WF_vars(Complete)

Spec == Init /\ [][Next("checked")]_vars /\ Fairness("checked")
UtilityRestartInit == Init /\ origin /\ readable /\ aligned
UtilityRestartBeforeSpec == UtilityRestartInit /\ [][Next("utilityBefore")]_vars /\ Fairness("utilityBefore")
UtilityRestartSpec == UtilityRestartInit /\ [][Next("utilityRead")]_vars /\ Fairness("utilityRead")
BeforeSpec == Init /\ [][Next("before")]_vars /\ Fairness("before")
SkipSpec == Init /\ [][Next("skip")]_vars /\ Fairness("skip")

CompleteNeedsQueueEvidence ==
    /\ probe \in {"CheckedEmpty", "DurableHandoff"} => readable /\ aligned
    /\ journal = "Complete" =>
        \/ evidence = "CheckedEmpty" /\ ~origin /\ head = "absent"
        \/ evidence = "DurableHandoff" /\ origin /\ head \in {"waiting", "handedOff", "accepted"}
NoMissingOrigin == origin => head \in {"waiting", "handedOff", "accepted"}
NoSuccessorMutation == successor = IF head = "accepted" THEN "head" ELSE "idle"
QueueWakeProgress == stable ~> (journal = "Complete" /\ (origin => head = "accepted"))

CutoverDropInit ==
    /\ Init /\ origin /\ aligned
CutoverEnroll ==
    /\ agentUp /\ head = "waiting"
    /\ head' = "member"
    /\ UNCHANGED <<agentUp, stable, readable, aligned, journal, probe, wake, origin, reserved, successor, evidence>>
CutoverWaitingDrop ==
    /\ agentUp /\ head = "waiting"
    /\ head' = "dropped" /\ evidence' = "dropReceipt"
    /\ UNCHANGED <<agentUp, stable, readable, aligned, journal, probe, wake, origin, reserved, successor>>
CutoverConsume ==
    /\ agentUp /\ head = "member"
    /\ head' = "covered" /\ evidence' = "episodeReceipt"
    /\ UNCHANGED <<agentUp, stable, readable, aligned, journal, probe, wake, origin, reserved, successor>>
CutoverDropSpec ==
    CutoverDropInit /\ [][CutoverEnroll \/ CutoverWaitingDrop \/ CutoverConsume \/ Crash \/ Boot]_vars
CutoverMemberCannotDrop ==
    /\ head = "dropped" => evidence = "dropReceipt"
    /\ head \in {"member", "covered"} => evidence # "dropReceipt"
    /\ head = "covered" => evidence = "episodeReceipt"

==============================================================================
