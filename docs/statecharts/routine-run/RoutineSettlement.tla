-------------------------- MODULE RoutineSettlement --------------------------
\* Refines RoutineRun.Submit and RecoverWithdraw at the owner actor boundary.
\* One stored routine intent and one owner original. Recovery covers all four
\* starting points, including a Herdr channel start still waiting unclaimed.
EXTENDS Naturals
CONSTANTS Scenario, Policy
VARIABLE s
vars == <<s>>

Starts == {"queued", "claimed", "approved", "herdr_idle"}
Recovery == Scenario = "recovery"
Fixed == Policy = "fixed"
Unsent == {"queued", "claimed", "herdr_idle"}
Init == \E start \in (IF Recovery THEN Starts ELSE {Scenario}):
    s = [start |-> start, owner |-> start, boundary |-> "open",
         row |-> "running", outcome |-> "none", keys |-> 0]

\* The run clock or an expired lease brings the same stored ticket to the actor.
Expire == /\ s.boundary = "open"
          /\ s' = [s EXCEPT !.boundary = IF Recovery THEN "recovering" ELSE "expired"]

\* The pre-key claim exists before the delivery deadline. The actor must
\* arbitrate the first approval against that deadline, even before a poll.
ApproveFirstKey == /\ s.boundary # "open" /\ s.owner = "claimed" /\ ~Fixed
                   /\ s' = [s EXCEPT !.owner = "approved"]

\* Once approved, the writer may still commit after the boundary and row close.
PayloadCommit == /\ s.boundary # "open" /\ s.owner = "approved"
                 /\ s' = [s EXCEPT !.owner = "possible", !.keys = 1]

\* An exact withdrawal commits before we can close the row. Failure to commit
\* or a lost ACK can stutter with the row running; the next tick tries again.
Withdraw == /\ Fixed /\ s.boundary # "open" /\ s.owner \in Unsent
            /\ s' = [s EXCEPT !.owner = "withdrawn"]

Close == /\ s.row = "running" /\ s.boundary # "open"
         /\ IF Fixed THEN s.owner \in {"withdrawn", "approved", "possible"}
                       ELSE Recovery
         /\ s' = [s EXCEPT !.row = IF Recovery THEN "interrupted" ELSE "failed",
                           !.outcome = CASE s.owner = "withdrawn" -> "withdrawn"
                                         [] Fixed -> "unconfirmed"
                                         [] OTHER -> "generic"]

Wait == UNCHANGED s
Next == Expire \/ ApproveFirstKey \/ PayloadCommit \/ Withdraw \/ Close \/ Wait
Spec == Init /\ [][Next]_vars /\ WF_vars(Expire) /\ WF_vars(Withdraw)
        /\ WF_vars(PayloadCommit) /\ WF_vars(Close)

WithdrawsBeforeKey == s.start \in Unsent => s.keys = 0
CloseAfterOwner == s.row # "running" =>
    IF s.start \in Unsent
    THEN s.owner = "withdrawn" /\ s.outcome = "withdrawn"
    ELSE s.owner \in {"approved", "possible"} /\ s.outcome = "unconfirmed"
ApprovedCanCommit == s.start = "approved" ~> (s.keys = 1)
EveryRunCloses == <>(s.row = IF Recovery THEN "interrupted" ELSE "failed")

\* One scheduled fire and the owner's independently durable disposition.
\* A poll can lose its claim after reading the owner and before locking the rows.
UnsentEvidence == {"cap", "retained_attempt", "refused_front", "refused_attempt"}
OtherObservations == {"not_armed", "unknown", "absent", "submitted"}
EvidenceMatches == {"exact", "namespace", "original", "ticket", "context", "fire", "attempt"}
ScheduledInit == \E match \in EvidenceMatches:
    s = [owner |-> "pending", match |-> match, claim |-> 0, readClaim |-> 2,
         closedClaim |-> 2, row |-> "running", active |-> TRUE, started |-> FALSE,
         restarted |-> FALSE, closes |-> 0]

OwnerObservation == /\ s.owner = "pending"
                    /\ \E observation \in UnsentEvidence \cup OtherObservations:
                         s' = [s EXCEPT !.owner = observation]

ExactUnsent == s.owner \in UnsentEvidence /\ s.match = "exact"
PollScheduled == /\ s.row = "running" /\ s.active /\ ~s.started /\ ExactUnsent
                 /\ s.readClaim # s.claim
                 /\ s' = [s EXCEPT !.readClaim = s.claim]

ReplaceClaim == /\ s.claim = 0 /\ s.row = "running" /\ s.active
                /\ s' = [s EXCEPT !.claim = 1]

RestartPoller == /\ ~s.restarted /\ s.row = "running"
                 /\ s' = [s EXCEPT !.restarted = TRUE, !.readClaim = 2]

CancelParent == /\ s.active /\ s.row = "running"
                /\ s' = [s EXCEPT !.active = FALSE]

AcknowledgeStart == /\ s.owner \in {"pending", "submitted"} /\ ~s.started
                    /\ s' = [s EXCEPT !.started = TRUE]

CloseScheduled == /\ Fixed /\ s.row = "running" /\ s.active /\ ~s.started
                  /\ s.readClaim = s.claim /\ ExactUnsent
                  /\ s' = [s EXCEPT !.row = "failed", !.closedClaim = s.readClaim,
                                    !.closes = @ + 1]

ScheduledNext == OwnerObservation \/ PollScheduled \/ ReplaceClaim \/ RestartPoller
                 \/ CancelParent \/ AcknowledgeStart \/ CloseScheduled \/ Wait
ScheduledSpec == ScheduledInit /\ [][ScheduledNext]_vars
                 /\ WF_vars(PollScheduled) /\ WF_vars(CloseScheduled)

ScheduledCloseProven == s.row = "failed" => ExactUnsent /\ ~s.started /\ s.active
ScheduledClaimFenced == s.row = "failed" => s.closedClaim = s.claim /\ s.closes = 1
EveryExactUnsentFireCloses == (ExactUnsent /\ s.active /\ ~s.started)
                             ~> (s.row = "failed" \/ ~s.active)
=============================================================================
