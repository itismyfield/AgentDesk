-------------------------- MODULE StaleTurnRelease --------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Policy, Scenario
VARIABLES phase, host, incarnation, proof, receipt, front, sends, screen
vars == <<phase, host, incarnation, proof, receipt, front, sends, screen>>

Init == /\ phase = "Held"
        /\ host = "Busy"
        /\ incarnation = 1
        /\ proof = 0
        /\ receipt = TRUE
        /\ front = "Queued"
        /\ sends = 0
        /\ screen \in {"Ready", "Unreadable", "Unclassified"}

HoldWithoutDelivery == /\ front = "Queued"
                       /\ front' = "Retained"
                       /\ UNCHANGED <<phase, host, incarnation, proof, receipt, sends, screen>>
Finish == /\ host = "Busy" /\ host' = "Closed"
          /\ UNCHANGED <<phase, incarnation, proof, receipt, front, sends, screen>>
Observe == /\ phase = "Held" /\ host = "Closed"
           /\ phase' = "Observed" /\ proof' = incarnation
           /\ UNCHANGED <<host, incarnation, receipt, front, sends, screen>>
Replace == /\ Scenario = "Safety" /\ phase = "Observed" /\ incarnation = 1
           /\ incarnation' = 2 /\ host' \in {"Busy", "Unknown"}
           /\ UNCHANGED <<phase, proof, receipt, front, sends, screen>>
Restart == /\ Scenario = "Safety" /\ phase \in {"Held", "Observed"} /\ incarnation = 1
           /\ phase' = "Boot" /\ proof' = 0 /\ incarnation' = 2
           /\ UNCHANGED <<host, receipt, front, sends, screen>>
Restore == /\ phase = "Boot" /\ phase' = "Held"
           /\ UNCHANGED <<host, incarnation, proof, receipt, front, sends, screen>>
Decide == /\ phase = "Observed"
          /\ phase' = IF Policy # "Old" /\ host = "Closed" /\ proof = incarnation
                         /\ (Policy # "ScreenGate" \/ screen = "Ready")
                      THEN "Released" ELSE "Refused"
          /\ UNCHANGED <<host, incarnation, proof, receipt, front, sends, screen>>
Overflow == /\ receipt /\ Scenario = "Cap"
            /\ Policy \in {"Old", "UnlinkedCap"} \/ front = "Delivered"
            /\ receipt' = FALSE
            /\ UNCHANGED <<phase, host, incarnation, proof, front, sends, screen>>
Deliver == /\ phase = "Released" /\ front \in {"Queued", "Retained"} /\ receipt
           /\ front' = "Delivered" /\ sends' = sends + 1
           /\ UNCHANGED <<phase, host, incarnation, proof, receipt, screen>>

Next == HoldWithoutDelivery \/ Finish \/ Observe \/ Replace \/ Restart \/ Restore
        \/ Decide \/ Overflow \/ Deliver
Spec == Init /\ [][Next]_vars /\ WF_vars(Finish) /\ WF_vars(Observe)
        /\ WF_vars(Decide) /\ WF_vars(Deliver) /\ WF_vars(Restore)

ExactExecution == phase = "Released" => host = "Closed" /\ proof = incarnation
CustodyReceipt == front \in {"Queued", "Retained"} => receipt
AtMostOnce == sends <= 1
VerifiedHoldReleases == (phase = "Observed" /\ host = "Closed" /\ proof = incarnation)
                        ~> (phase = "Released" /\ front = "Delivered")
=============================================================================
