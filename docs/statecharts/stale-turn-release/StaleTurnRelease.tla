-------------------------- MODULE StaleTurnRelease --------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Policy, Scenario
VARIABLES phase, host, incarnation, proof, receipt, front, sends
vars == <<phase, host, incarnation, proof, receipt, front, sends>>

Init == /\ phase = "Held"
        /\ host = "Busy"
        /\ incarnation = 1
        /\ proof = 0
        /\ receipt = TRUE
        /\ front = "Queued"
        /\ sends = 0

HoldWithoutDelivery == /\ front = "Queued"
                       /\ front' = "Retained"
                       /\ UNCHANGED <<phase, host, incarnation, proof, receipt, sends>>
Finish == /\ host = "Busy" /\ host' = "Closed"
          /\ UNCHANGED <<phase, incarnation, proof, receipt, front, sends>>
Observe == /\ phase = "Held" /\ host = "Closed"
           /\ phase' = "Observed" /\ proof' = incarnation
           /\ UNCHANGED <<host, incarnation, receipt, front, sends>>
Replace == /\ Scenario = "Safety" /\ phase = "Observed" /\ incarnation = 1
           /\ incarnation' = 2 /\ host' \in {"Busy", "Unknown"}
           /\ UNCHANGED <<phase, proof, receipt, front, sends>>
Restart == /\ Scenario = "Safety" /\ phase \in {"Held", "Observed"} /\ incarnation = 1
           /\ phase' = "Boot" /\ proof' = 0 /\ incarnation' = 2
           /\ UNCHANGED <<host, receipt, front, sends>>
Restore == /\ phase = "Boot" /\ phase' = "Held"
           /\ UNCHANGED <<host, incarnation, proof, receipt, front, sends>>
Decide == /\ phase = "Observed"
          /\ phase' = IF Policy = "New" /\ host = "Closed" /\ proof = incarnation
                      THEN "Released" ELSE "Refused"
          /\ UNCHANGED <<host, incarnation, proof, receipt, front, sends>>
Overflow == /\ receipt /\ Scenario = "Cap"
            /\ Policy = "Old" \/ front = "Delivered"
            /\ receipt' = FALSE
            /\ UNCHANGED <<phase, host, incarnation, proof, front, sends>>
Deliver == /\ phase = "Released" /\ front \in {"Queued", "Retained"} /\ receipt
           /\ front' = "Delivered" /\ sends' = sends + 1
           /\ UNCHANGED <<phase, host, incarnation, proof, receipt>>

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
