----------------------- MODULE QueuedClearSettlement -----------------------
EXTENDS TLC, Naturals
CONSTANT Scenario, Preserve, Exact
VARIABLES proof, terminal, cleared, row, retained, receipt, hourglass, checks, ack, restarted,
          prefix, limit, sameSource, through, member, resultEnd
capture == <<prefix, limit, sameSource>>
evidence == <<proof, through, member, resultEnd>>
vars == <<proof, terminal, cleared, row, retained, receipt, hourglass, checks, ack, restarted,
          prefix, limit, sameSource, through, member, resultEnd>>
Inputs == {"old", "next"}
Cap == 5
CloserEnd == 4
Candidate(ticket, id, last) == [ticket |-> ticket, id |-> id, last |-> last]
Missing == Candidate("none", "none", 0)
OwnMember == Candidate("old", "input", 2)
Init == /\ proof = "none" /\ terminal = "none" /\ cleared = FALSE
        /\ row = "old" /\ retained = FALSE /\ receipt = "none"
        /\ hourglass = {"old"} /\ checks = [input \in Inputs |-> 0]
        /\ ack = FALSE /\ restarted = FALSE
        /\ prefix \in (IF Scenario = "Running" THEN {2, 3} ELSE {CloserEnd})
        /\ limit \in {0, prefix, prefix + 1, Cap + 1} /\ sameSource \in BOOLEAN
        /\ through = 0 /\ member = Missing /\ resultEnd = 0

OwnProof == proof \in {"Executed", "Posted"}
AcquireProof ==
    /\ proof = "none" /\ ~cleared /\ proof' = Scenario
    /\ terminal' = IF Scenario = "Executed" THEN "completed" ELSE "none"
    /\ resultEnd' = IF Scenario = "Executed" THEN CloserEnd ELSE 0
    /\ member' \in CASE Scenario = "Posted" -> {Missing}
                    [] Scenario = "Executed" -> {OwnMember}
                    [] OTHER -> {Missing, OwnMember}
    /\ UNCHANGED <<capture, through, cleared, row, retained, receipt, hourglass, checks, ack, restarted>>
Clear ==
    /\ ~cleared /\ proof # "none"
    /\ sameSource /\ limit \in 1..Cap /\ through' = limit
    /\ cleared' = TRUE /\ retained' = Preserve
    /\ terminal' = IF ~Preserve /\ terminal = "none" THEN "cancelled" ELSE terminal
    /\ UNCHANGED <<capture, proof, member, resultEnd, row, receipt, hourglass, checks, ack, restarted>>
RetireBeforeSettlement ==
    /\ cleared /\ ~Preserve /\ row = "old"
    /\ row' = "empty" /\ ack' = TRUE /\ receipt' = terminal
    /\ UNCHANGED <<capture, evidence, terminal, cleared, retained, hourglass, checks, restarted>>
DetachAfterCustody ==
    /\ cleared /\ retained /\ row = "old"
    /\ row' = "empty"
    /\ UNCHANGED <<capture, evidence, terminal, cleared, retained, receipt, hourglass, checks, ack, restarted>>
StartSuccessor ==
    /\ cleared /\ row = "empty"
    /\ row' = "next" /\ hourglass' = hourglass \cup {"next"}
    /\ UNCHANGED <<capture, evidence, terminal, cleared, retained, receipt, checks, ack, restarted>>
Restart ==
    /\ cleared /\ retained /\ ~ack /\ ~restarted
    /\ restarted' = TRUE
    /\ UNCHANGED <<capture, evidence, terminal, cleared, row, retained, receipt, hourglass, checks, ack>>
ReplayMembership ==
    /\ cleared /\ retained /\ terminal = "none" /\ prefix = CloserEnd /\ member = Missing
    /\ \E c \in {OwnMember, Candidate("next", "input", 2), Candidate("old", "other", 2),
                 Candidate("old", "input", through + 1)} :
          /\ c.ticket = "old" /\ c.id = "input" /\ c.last <= through
          /\ member' = c
    /\ UNCHANGED <<capture, proof, through, terminal, resultEnd, cleared, row, retained,
                   receipt, hourglass, checks, ack, restarted>>
Native(kind, last) == [kind |-> kind, last |-> last]
Proposals ==
    {Native("Executed", through + 1), Native("Abandoned", prefix)}
    \cup (IF prefix = CloserEnd THEN {Native("Executed", prefix)} ELSE {})
AdmitsNative(p) == p.kind = "Executed" /\ p.last <= through
ResolveRetained ==
    /\ cleared /\ retained /\ terminal = "none"
    /\ \/ /\ prefix < CloserEnd /\ terminal' = "cancelled" /\ resultEnd' = 0
       \/ /\ member # Missing
          /\ \E p \in Proposals :
                /\ AdmitsNative(p)
                /\ resultEnd' = p.last
                /\ terminal' = IF p.kind = "Executed" THEN "completed" ELSE p.kind
    /\ UNCHANGED <<capture, proof, through, member, cleared, row, retained, receipt,
                   hourglass, checks, ack, restarted>>
RecordBeforeRetire ==
    /\ cleared /\ retained /\ terminal = "completed" /\ ~ack /\ checks["old"] = 0
    /\ LET target == IF Exact THEN "old" ELSE IF row = "next" THEN "next" ELSE "old"
       IN /\ hourglass' = hourglass \ {target}
          /\ checks' = [checks EXCEPT ![target] = 1]
    /\ receipt' = terminal
    /\ UNCHANGED <<capture, evidence, terminal, cleared, row, retained, ack, restarted>>
Finish ==
    /\ cleared /\ ~ack /\ terminal # "none"
    /\ (~OwnProof \/ (receipt = "completed" /\ checks["old"] = 1))
    /\ ack' = TRUE /\ retained' = FALSE
    /\ receipt' = terminal /\ row' = IF row = "old" THEN "empty" ELSE row
    /\ UNCHANGED <<capture, evidence, terminal, cleared, hourglass, checks, restarted>>

Next == AcquireProof \/ Clear \/ RetireBeforeSettlement \/ DetachAfterCustody \/ StartSuccessor
        \/ Restart \/ ReplayMembership \/ ResolveRetained \/ RecordBeforeRetire \/ Finish
Spec == Init /\ [][Next]_vars
        /\ WF_vars(AcquireProof) /\ WF_vars(Clear)
        /\ WF_vars(DetachAfterCustody) /\ WF_vars(StartSuccessor)
        /\ WF_vars(ReplayMembership) /\ WF_vars(ResolveRetained)
        /\ WF_vars(RecordBeforeRetire) /\ WF_vars(RetireBeforeSettlement) /\ WF_vars(Finish)
NoFalseCancellation == OwnProof => terminal # "cancelled"
NoLostCompletionCustody ==
    cleared /\ OwnProof /\ row # "old" =>
        retained \/ (checks["old"] = 1 /\ "old" \notin hourglass /\ receipt = "completed")
NoUnsatisfiedAck ==
    ack /\ OwnProof => checks["old"] = 1 /\ "old" \notin hourglass /\ receipt = "completed"
NoSuccessorEffects == checks["next"] = 0 /\ (row = "next" => "next" \in hourglass)
NoUnprovenCheck ==
    /\ ~OwnProof => checks["old"] = 0
    /\ cleared => sameSource /\ through = limit /\ prefix <= through /\ through <= Cap
    /\ member \in {Missing, OwnMember}
    /\ terminal \in {"none", "completed", "cancelled"}
    /\ terminal = "completed" =>
          OwnProof /\ member = OwnMember /\ resultEnd = CloserEnd /\ (cleared => resultEnd <= through)
ClearAllowsSuccessor == cleared ~> (row = "next")
ProofEventuallySettles ==
    /\ (cleared /\ OwnProof) ~> (ack /\ checks["old"] = 1 /\ "old" \notin hourglass)
    /\ (cleared /\ ~OwnProof) ~> (ack /\ terminal = "cancelled" /\ receipt = "cancelled")
=============================================================================
