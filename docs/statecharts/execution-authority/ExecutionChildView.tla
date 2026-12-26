------------------------- MODULE ExecutionChildView -------------------------
EXTENDS ExecutionAuthority
CONSTANT ChildMode
VARIABLES childRecorded, childVisible, childPermit, childRest
childVars == <<childRecorded, childVisible, childPermit, childRest>>
allVars == <<vars, childVars>>
ChildInit == Init /\ childRecorded = TRUE /\ childVisible = FALSE
                 /\ childPermit = "none" /\ childRest = 0
\* O-a prepares a reader view; it does not install the parent's permit for the child.
ReadChild ==
    /\ ~childVisible
    /\ childVisible' = (ChildMode # "missing")
    /\ childPermit' = IF ChildMode = "alias" THEN "parent" ELSE "none"
    /\ childRest' = IF ChildMode = "rest" THEN 1 ELSE 0
    /\ UNCHANGED <<vars, childRecorded>>
ChildNext == (Next /\ UNCHANGED childVars) \/ ReadChild
ChildSpec == ChildInit /\ [][ChildNext]_allVars /\ WF_allVars(ReadChild) /\ Fairness
ChildRecordRead == <>childVisible
ChildOwnPermit == childPermit = "none"
ChildRecordedNoRest == childRest = 0

ChildMoveInit ==
    /\ MoveInit /\ childRecorded = TRUE /\ childVisible = FALSE
    /\ childPermit = "A" /\ childRest = "unrequested"

ChildSelectMove ==
    /\ childRest = "unrequested"
    /\ childRest' = "held" /\ childVisible' = TRUE
    /\ UNCHANGED <<vars, childRecorded, childPermit>>

ParentMoved == pg = "B" /\ pend.phase = "served"
ChildObserveEnd ==
    /\ childRest = "held" /\ (ParentMoved \/ ChildMode = "early")
    /\ childRest' = "confirmed"
    /\ UNCHANGED <<vars, childRecorded, childVisible, childPermit>>

ChildReleaseAndTransfer ==
    /\ childRest = "confirmed" /\ (ParentMoved \/ ChildMode = "early")
    /\ childRecorded' = FALSE /\ childPermit' = "B" /\ childRest' = "released"
    /\ UNCHANGED <<vars, childVisible>>

ChildOpenFresh ==
    /\ childRest = "released" /\ ~childRecorded /\ ParentMoved
    /\ childRest' = "served" /\ childVisible' = FALSE
    /\ UNCHANGED <<vars, childRecorded, childPermit>>

ChildMoveNext ==
    (MoveNext /\ UNCHANGED childVars) \/ ChildSelectMove \/ ChildObserveEnd
    \/ ChildReleaseAndTransfer \/ ChildOpenFresh
ChildMoveSpec ==
    /\ ChildMoveInit /\ [][ChildMoveNext]_allVars /\ MoveFairness
    /\ WF_allVars(ChildSelectMove) /\ WF_allVars(ChildObserveEnd)
    /\ WF_allVars(ChildReleaseAndTransfer) /\ WF_allVars(ChildOpenFresh)
ChildMovesAfterParent == childPermit = "B" => ParentMoved
ChildMoveReleased == childPermit = "B" => ~childRecorded
ChildInputPreserved == childRest \in {"held", "confirmed", "released"} => childVisible
ChildMoveCompletes == <>(childRest = "served")
ChildMoveHeld == <>[](childRest = "held" /\ childVisible /\ childRecorded /\ childPermit = "A" /\ pend.ended = "unknown")

=============================================================================
