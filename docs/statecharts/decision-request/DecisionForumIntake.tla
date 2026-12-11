---- MODULE DecisionForumIntake ----
EXTENDS Naturals, FiniteSets

CONSTANTS Choices, Replies
VARIABLES post, approval, admitted, jobs, writes, restarted

Selection == "selection"
Events == Replies \cup {Selection}
Vars == <<post, approval, admitted, jobs, writes, restarted>>

Init ==
    /\ post = "pending"
    /\ approval = "none"
    /\ admitted = {}
    /\ jobs = [e \in Events |-> "absent"]
    /\ writes = [e \in Events |-> 0]
    /\ restarted = FALSE

Post ==
    /\ post = "pending"
    /\ post' = "posting"
    /\ UNCHANGED <<approval, admitted, jobs, writes, restarted>>

Arm ==
    /\ post = "posting"
    /\ post' = "open"
    /\ UNCHANGED <<approval, admitted, jobs, writes, restarted>>

Admit(e) ==
    /\ post = "open"
    /\ e \notin admitted
    /\ admitted' = admitted \cup {e}
    /\ jobs' = [jobs EXCEPT ![e] = "pending"]
    /\ UNCHANGED <<writes, restarted>>

Choose(c) ==
    /\ Admit(Selection)
    /\ approval' = c
    /\ post' = "selected"

Reply(e) ==
    /\ e \in Replies
    /\ Admit(e)
    /\ UNCHANGED <<post, approval>>

Move(e, from, to) ==
    /\ jobs[e] = from
    /\ jobs' = [jobs EXCEPT ![e] = to]
    /\ UNCHANGED <<post, approval, admitted, writes, restarted>>

Dispatch(e) == Move(e, "pending", "waiting")
Retry(e) == Move(e, "waiting", "retry")
Journal(e) == Move(e, "waiting", "journaled") \/ Move(e, "retry", "journaled")

Write(e) ==
    /\ jobs[e] = "journaled"
    /\ jobs' = [jobs EXCEPT ![e] = "written"]
    /\ writes' = [writes EXCEPT ![e] = @ + 1]
    /\ UNCHANGED <<post, approval, admitted, restarted>>

Receipt(e) == Move(e, "written", "delivered")
Refused(e) == Move(e, "retry", "failed")

Restart ==
    /\ ~restarted
    /\ restarted' = TRUE
    /\ jobs' = [e \in Events |-> IF jobs[e] \in {"journaled", "written"} THEN "unknown_closed" ELSE jobs[e]]
    /\ UNCHANGED <<post, approval, admitted, writes>>

Terminal == {"delivered", "failed", "unknown_closed"}

Close ==
    /\ post = "selected"
    /\ jobs[Selection] \in Terminal
    /\ post' = "closed"
    /\ UNCHANGED <<approval, admitted, jobs, writes, restarted>>

Next ==
    \/ Post \/ Arm \/ Restart \/ Close
    \/ \E c \in Choices : Choose(c)
    \/ \E e \in Replies : Reply(e)
    \/ \E e \in Events : Dispatch(e) \/ Retry(e) \/ Journal(e) \/ Write(e) \/ Receipt(e) \/ Refused(e)

Spec ==
    /\ Init /\ [][Next]_Vars
    /\ WF_Vars(Close)
    /\ \A e \in Events : WF_Vars(Dispatch(e)) /\ WF_Vars(Journal(e)) /\ WF_Vars(Write(e)) /\ WF_Vars(Receipt(e))

AtMostOneWrite == \A e \in Events : writes[e] <= 1
DeliveredExactlyOnce == \A e \in Events : jobs[e] = "delivered" => writes[e] = 1
AdmissionSurvives == \A e \in Events : (e \in admitted) <=> (jobs[e] # "absent")
SelectionRecorded == (Selection \in admitted) <=> (approval \in Choices)
ClosedKeepsSelection == post = "closed" => jobs[Selection] \in Terminal
EventuallyAccounted == \A e \in Events : (e \in admitted) ~> (jobs[e] \in Terminal)
CloseAfterSelection == (post = "selected") ~> (post = "closed")
====
