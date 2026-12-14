----------------------- MODULE QueuedClearSettlement -----------------------
EXTENDS TLC, Naturals
CONSTANT Scenario, Preserve, Exact
VARIABLES proof, terminal, cleared, row, retained, receipt, hourglass, checks, ack, restarted
vars == <<proof, terminal, cleared, row, retained, receipt, hourglass, checks, ack, restarted>>
Inputs == {"old", "next"}
Init == /\ proof = "none" /\ terminal = "none" /\ cleared = FALSE
        /\ row = "old" /\ retained = FALSE /\ receipt = "none"
        /\ hourglass = {"old"} /\ checks = [input \in Inputs |-> 0]
        /\ ack = FALSE /\ restarted = FALSE

OwnProof == proof \in {"Executed", "Posted"}
AcquireProof ==
    /\ proof = "none" /\ ~cleared /\ proof' = Scenario
    /\ terminal' = IF Scenario = "Executed" THEN "completed" ELSE "none"
    /\ UNCHANGED <<cleared, row, retained, receipt, hourglass, checks, ack, restarted>>
Clear ==
    /\ ~cleared /\ proof # "none"
    /\ cleared' = TRUE /\ retained' = Preserve
    /\ terminal' = IF ~Preserve /\ terminal = "none" THEN "cancelled" ELSE terminal
    /\ UNCHANGED <<proof, row, receipt, hourglass, checks, ack, restarted>>
RetireBeforeSettlement ==
    /\ cleared /\ ~Preserve /\ row = "old"
    /\ row' = "empty" /\ ack' = TRUE /\ receipt' = terminal
    /\ UNCHANGED <<proof, terminal, cleared, retained, hourglass, checks, restarted>>
DetachAfterCustody ==
    /\ cleared /\ retained /\ row = "old"
    /\ row' = "empty"
    /\ UNCHANGED <<proof, terminal, cleared, retained, receipt, hourglass, checks, ack, restarted>>
StartSuccessor ==
    /\ cleared /\ row = "empty"
    /\ row' = "next" /\ hourglass' = hourglass \cup {"next"}
    /\ UNCHANGED <<proof, terminal, cleared, retained, receipt, checks, ack, restarted>>
Restart ==
    /\ cleared /\ retained /\ ~ack /\ ~restarted
    /\ restarted' = TRUE
    /\ UNCHANGED <<proof, terminal, cleared, row, retained, receipt, hourglass, checks, ack>>
ResolveRetained ==
    /\ cleared /\ retained /\ terminal = "none"
    /\ terminal' = IF OwnProof THEN "completed" ELSE "cancelled"
    /\ UNCHANGED <<proof, cleared, row, retained, receipt, hourglass, checks, ack, restarted>>
RecordBeforeRetire ==
    /\ cleared /\ retained /\ terminal = "completed" /\ ~ack /\ checks["old"] = 0
    /\ LET target == IF Exact THEN "old" ELSE IF row = "next" THEN "next" ELSE "old"
       IN /\ hourglass' = hourglass \ {target}
          /\ checks' = [checks EXCEPT ![target] = 1]
    /\ receipt' = terminal
    /\ UNCHANGED <<proof, terminal, cleared, row, retained, ack, restarted>>
Finish ==
    /\ cleared /\ ~ack /\ terminal # "none"
    /\ (~OwnProof \/ (receipt = "completed" /\ checks["old"] = 1))
    /\ ack' = TRUE /\ retained' = FALSE
    /\ receipt' = terminal /\ row' = IF row = "old" THEN "empty" ELSE row
    /\ UNCHANGED <<proof, terminal, cleared, hourglass, checks, restarted>>

Next == AcquireProof \/ Clear \/ RetireBeforeSettlement \/ DetachAfterCustody \/ StartSuccessor
        \/ Restart \/ ResolveRetained \/ RecordBeforeRetire \/ Finish
Spec == Init /\ [][Next]_vars
        /\ WF_vars(AcquireProof) /\ WF_vars(Clear)
        /\ WF_vars(DetachAfterCustody) /\ WF_vars(StartSuccessor) /\ WF_vars(ResolveRetained)
        /\ WF_vars(RecordBeforeRetire) /\ WF_vars(RetireBeforeSettlement) /\ WF_vars(Finish)
NoFalseCancellation == OwnProof => terminal # "cancelled"
NoLostCompletionCustody ==
    cleared /\ OwnProof /\ row # "old" =>
        retained \/ (checks["old"] = 1 /\ "old" \notin hourglass /\ receipt = "completed")
NoUnsatisfiedAck ==
    ack /\ OwnProof => checks["old"] = 1 /\ "old" \notin hourglass /\ receipt = "completed"
NoSuccessorEffects == checks["next"] = 0 /\ (row = "next" => "next" \in hourglass)
NoUnprovenCheck == ~OwnProof => checks["old"] = 0
ClearAllowsSuccessor == cleared ~> (row = "next")
ProofEventuallySettles ==
    (cleared /\ OwnProof) ~> (ack /\ checks["old"] = 1 /\ "old" \notin hourglass)
=============================================================================
