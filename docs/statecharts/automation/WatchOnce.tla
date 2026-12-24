-------------------------- MODULE WatchOnce --------------------------
EXTENDS Naturals
CONSTANT StableOrigin
VARIABLES phase, accepted, stoppedAt
vars == <<phase, accepted, stoppedAt>>
Init == /\ phase = "Waiting"
        /\ accepted = 0
        /\ stoppedAt = 0
Move(src, dst) == /\ phase \in src
                  /\ phase' \in dst
                  /\ UNCHANGED <<accepted, stoppedAt>>
Admit == /\ phase = "Admitting"
         /\ phase' = "Accepted"
         /\ accepted' = IF accepted < 2 THEN accepted + 1 ELSE accepted
         /\ UNCHANGED stoppedAt
Recover == /\ phase = "Recovering"
           /\ phase' = IF StableOrigin /\ accepted > 0 THEN "Completed" ELSE "Waiting"
           /\ UNCHANGED <<accepted, stoppedAt>>
Stop == /\ phase \in {"Waiting","Checking","Admitting","Recovering","Unconfirmed"}
        /\ phase' = "Stopped"
        /\ stoppedAt' = accepted
        /\ UNCHANGED accepted
Next == \/ Move({"Waiting"}, {"Checking"})
        \/ Move({"Checking"}, {"Waiting","Admitting"})
        \/ Move({"Admitting"}, {"Waiting"})
        \/ Admit
        \/ Move({"Accepted"}, {"Completed"})
        \/ Move({"Accepted","Admitting","Unconfirmed"}, {"Recovering"})
        \/ Recover
        \/ Move({"Recovering"}, {"Unconfirmed"})
        \/ Stop
        \/ Move({"Waiting","Checking","Admitting","Unconfirmed"}, {"Expired"})
        \/ Move({"Stopped","Expired","Completed"}, {phase})
OncePerCondition == accepted <= 1
StopBeatsLateInput == phase = "Stopped" => accepted = stoppedAt
CompletedHasReceipt == phase = "Completed" => accepted > 0
=======================================================================
