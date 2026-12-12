---- MODULE DecisionForumIntake ----
EXTENDS Naturals, FiniteSets

CONSTANTS Choices, Replies
VARIABLES post, approval, admitted, jobs, pending, held, received, writes, restarted

Selection == "selection"
Events == Replies \cup {Selection}
Empty == <<>>
Body(e) == <<"approved", e>>
Payload == <<pending, held, received>>
Vars == <<post, approval, admitted, jobs, Payload, writes, restarted>>

Init ==
    /\ post = "pending"
    /\ approval = "none"
    /\ admitted = {}
    /\ jobs = [e \in Events |-> "absent"]
    /\ pending = [e \in Events |-> Empty]
    /\ held = [e \in Events |-> Empty]
    /\ received = [e \in Events |-> Empty]
    /\ writes = [e \in Events |-> 0]
    /\ restarted = FALSE

Publish(from, to) ==
    /\ post = from
    /\ post' = to
    /\ UNCHANGED <<approval, admitted, jobs, Payload, writes, restarted>>

Admit(e) ==
    /\ post = "open"
    /\ e \notin admitted
    /\ admitted' = admitted \cup {e}
    /\ jobs' = [jobs EXCEPT ![e] = "pending"]
    /\ pending' = [pending EXCEPT ![e] = Body(e)]
    /\ UNCHANGED <<held, received, writes, restarted>>

Choose(c) ==
    /\ Admit(Selection)
    /\ approval' = c
    /\ post' = "selected"

Reply(e) ==
    /\ e \in Replies
    /\ Admit(e)
    /\ UNCHANGED <<post, approval>>

Reserve(e) ==
    /\ jobs[e] = "pending"
    /\ jobs' = [jobs EXCEPT ![e] = "resolving"]
    /\ held' = [held EXCEPT ![e] = pending[e]]
    /\ pending' = [pending EXCEPT ![e] = Empty]
    /\ UNCHANGED <<post, approval, admitted, received, writes, restarted>>

Move(e, from, to) ==
    /\ jobs[e] \in from
    /\ jobs' = [jobs EXCEPT ![e] = to]
    /\ UNCHANGED <<post, approval, admitted, Payload, writes, restarted>>

Queue(e) == Move(e, {"resolving", "retry"}, "waiting")
Retry(e) == Move(e, {"resolving"}, "retry")
Journal(e) == Move(e, {"resolving", "waiting", "retry"}, "journaled")

Write(e) ==
    /\ jobs[e] = "journaled"
    /\ jobs' = [jobs EXCEPT ![e] = "written"]
    /\ received' = [received EXCEPT ![e] = held[e]]
    /\ writes' = [writes EXCEPT ![e] = @ + 1]
    /\ held' = [held EXCEPT ![e] = Empty]
    /\ UNCHANGED <<post, approval, admitted, pending, restarted>>

Receipt(e) == Move(e, {"written"}, "delivered")
Refused(e) ==
    /\ jobs[e] \in {"retry", "waiting", "journaled"}
    /\ jobs' = [jobs EXCEPT ![e] = "failed"]
    /\ held' = [held EXCEPT ![e] = Empty]
    /\ UNCHANGED <<post, approval, admitted, pending, received, writes, restarted>>

AfterRestart(s) ==
    CASE s \in {"resolving", "retry"} -> "failed"
      [] s \in {"journaled", "written"} -> "unknown_closed"
      [] OTHER -> s

Restart ==
    /\ ~restarted
    /\ restarted' = TRUE
    /\ jobs' = [e \in Events |-> AfterRestart(jobs[e])]
    /\ held' = [e \in Events |-> IF jobs[e] = "waiting" THEN held[e] ELSE Empty]
    /\ UNCHANGED <<post, approval, admitted, pending, received, writes>>

Terminal == {"delivered", "failed", "unknown_closed"}
Close == jobs[Selection] \in Terminal /\ Publish("selected", "closed")

Next ==
    \/ Publish("pending", "posting") \/ Publish("posting", "open") \/ Restart \/ Close
    \/ \E c \in Choices : Choose(c)
    \/ \E e \in Replies : Reply(e)
    \/ \E e \in Events : Reserve(e) \/ Queue(e) \/ Retry(e) \/ Journal(e) \/ Write(e) \/ Receipt(e) \/ Refused(e)

Spec ==
    /\ Init /\ [][Next]_Vars
    /\ WF_Vars(Close)
    /\ \A e \in Events : WF_Vars(Reserve(e)) /\ WF_Vars(Journal(e)) /\ WF_Vars(Write(e)) /\ WF_Vars(Receipt(e))

AtMostOneWrite == \A e \in Events : writes[e] <= 1
DeliveredExactlyOnce == \A e \in Events : jobs[e] = "delivered" => writes[e] = 1
AdmissionSurvives == \A e \in Events : (e \in admitted) <=> (jobs[e] # "absent")
Custody == \A e \in Events :
    /\ pending[e] = (IF jobs[e] = "pending" THEN Body(e) ELSE Empty)
    /\ held[e] = (IF jobs[e] \in {"resolving", "waiting", "retry", "journaled"} THEN Body(e) ELSE Empty)
    /\ received[e] = (IF writes[e] = 1 THEN Body(e) ELSE Empty)
RefusalUnsent == \A e \in Events : jobs[e] = "failed" => writes[e] = 0
SelectionRecorded == (Selection \in admitted) <=> (approval \in Choices)
ClosedKeepsSelection == post = "closed" => jobs[Selection] \in Terminal
EventuallyAccounted == \A e \in Events : (e \in admitted) ~> (jobs[e] \in Terminal)
CloseAfterSelection == (post = "selected") ~> (post = "closed")
====
