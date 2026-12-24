---------------------- MODULE DelegationThreadWorker ----------------------
EXTENDS Naturals
CONSTANT Mode
VARIABLES requests, opened, recorded, worker, starts, parent, nested, cards
vars == <<requests, opened, recorded, worker, starts, parent, nested, cards>>
Terminal == {"done", "cancelled"}
Init == /\ requests = 0 /\ opened = 0 /\ recorded = 0 /\ worker = "none" /\ starts = 0
        /\ parent = "running" /\ nested = 0 /\ cards = 0
Place == /\ requests < 2 /\ recorded = 0
    /\ requests' = requests + 1 /\ opened' = opened + 1
    /\ (IF Mode = "StartBeforeRecord"
       THEN recorded' = 0 /\ worker' = (IF worker = "none" THEN "accepted" ELSE worker) /\ starts' = starts + 1
       ELSE recorded' = opened + 1 /\ worker' = "placed" /\ starts' = starts)
    /\ UNCHANGED <<parent, nested, cards>>
Retry == /\ requests < 2 /\ recorded # 0 /\ requests' = requests + 1
    /\ UNCHANGED <<opened, recorded, worker, starts, parent, nested, cards>>
Start == /\ worker = "placed" /\ worker' = "accepted" /\ starts' = starts + 1
    /\ UNCHANGED <<requests, opened, recorded, parent, nested, cards>>
Run == /\ worker = "accepted" /\ worker' = "running"
    /\ UNCHANGED <<requests, opened, recorded, starts, parent, nested, cards>>
Finish == /\ worker = "running" /\ worker' = "done"
    /\ UNCHANGED <<requests, opened, recorded, starts, parent, nested, cards>>
Stop == /\ worker \in {"accepted", "running"} /\ worker' = "cancelled"
    /\ parent' = (IF Mode = "StopParent" THEN "cancelled" ELSE parent)
    /\ UNCHANGED <<requests, opened, recorded, starts, nested, cards>>
WorkerDelegates == /\ worker = "running" /\ nested = 0
    /\ nested' = (IF Mode = "Recursive" THEN 1 ELSE 0)
    /\ UNCHANGED <<requests, opened, recorded, worker, starts, parent, cards>>
Card == /\ worker \in Terminal /\ cards = 0 /\ cards' = 1
    /\ UNCHANGED <<requests, opened, recorded, worker, starts, parent, nested>>
Done == cards = 1 /\ UNCHANGED vars
Next == Place \/ Retry \/ Start \/ Run \/ Finish \/ Stop \/ WorkerDelegates \/ Card \/ Done
Spec == Init /\ [][Next]_vars /\ WF_vars(Start) /\ WF_vars(Run) /\ WF_vars(Finish) /\ WF_vars(Card)
OneWorker == opened <= 1 /\ starts <= 1
ParentUntouched == parent = "running"
NoNestedDelegation == nested = 0
CardAfterTerminal == cards = 1 => worker \in Terminal
AcceptedGetsCard == (worker = "accepted") ~> (cards = 1)
=============================================================================
