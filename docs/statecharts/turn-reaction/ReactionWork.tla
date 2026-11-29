---------------------------- MODULE ReactionWork ----------------------------
EXTENDS Naturals
CONSTANT RecoveryHours, TombstoneHours, ReadRegistry, KeepLive
VARIABLES hour, custody, settled, executed, work, captured, proved, terminal,
          everTerminal, lateRecovery, duplicateRecovery, capacityLoss, posted, pending,
          requests, restarts
vars == <<hour, custody, settled, executed, work, captured, proved, terminal,
          everTerminal, lateRecovery, duplicateRecovery, capacityLoss, posted, pending,
          requests, restarts>>

\* Boundary classes for the 48h owed, 72h recovery, 7d sweep and 8d reaction/GC checks.
Hours == {0, 1, 47, 48, 49, 71, 72, 73, 167, 168, 169, 191, 192, 193, 239, 240, 241, 384}
Live == {"owed", "proved"}
Terminal == {"done", "expired"}
Init == /\ hour = 0 /\ custody = TRUE /\ settled = FALSE /\ executed \in BOOLEAN
        /\ work = "none" /\ captured = 0 /\ proved = 0 /\ terminal = 0
        /\ everTerminal = FALSE /\ lateRecovery = FALSE /\ duplicateRecovery = FALSE
        /\ capacityLoss = FALSE /\ posted = FALSE /\ pending = TRUE
        /\ requests = 0 /\ restarts = 0

Tick == /\ hour' \in {h \in Hours : h > hour}
        /\ UNCHANGED <<custody, settled, executed, work, captured, proved, terminal,
                       everTerminal, lateRecovery, duplicateRecovery, capacityLoss, posted,
                       pending, requests, restarts>>

\* The native result outlives both a failed initial capture and custody acknowledgement.
Record == /\ ~settled /\ settled' = TRUE
          /\ work' \in (IF executed THEN {"none", "owed"} ELSE {"none"})
          /\ captured' = hour
          /\ UNCHANGED <<hour, custody, executed, proved, terminal, everTerminal, lateRecovery,
                         duplicateRecovery, capacityLoss, posted, pending, requests, restarts>>
Ack == /\ custody /\ settled /\ custody' = FALSE
       /\ UNCHANGED <<hour, settled, executed, work, captured, proved, terminal, everTerminal,
                      lateRecovery, duplicateRecovery, capacityLoss, posted, pending, requests,
                      restarts>>
Recover == /\ settled /\ executed /\ work = "none" /\ hour <= RecoveryHours
           /\ work' = "owed" /\ captured' = hour
           /\ lateRecovery' = (hour > 72) /\ duplicateRecovery' = everTerminal
           /\ UNCHANGED <<hour, custody, settled, executed, proved, terminal, everTerminal,
                          capacityLoss, posted, pending, requests, restarts>>
Post == /\ ~posted /\ posted' = TRUE
        /\ UNCHANGED <<hour, custody, settled, executed, work, captured, proved, terminal,
                       everTerminal, lateRecovery, duplicateRecovery, capacityLoss, pending,
                       requests, restarts>>
Prove == /\ work = "owed" /\ posted /\ hour < captured + 48
         /\ work' = "proved" /\ proved' = hour
         /\ UNCHANGED <<hour, custody, settled, executed, captured, terminal, everTerminal,
                        lateRecovery, duplicateRecovery, capacityLoss, posted, pending, requests,
                        restarts>>
Apply == /\ work = "proved" /\ hour < proved + 192
         /\ work' = "done" /\ terminal' = hour /\ everTerminal' = TRUE
         /\ pending' = FALSE /\ requests' = IF pending THEN requests + 1 ELSE requests
         /\ UNCHANGED <<hour, custody, settled, executed, captured, proved, lateRecovery,
                        duplicateRecovery, capacityLoss, posted, restarts>>
Expire == /\ (work = "owed" /\ hour >= captured + 48)
                \/ (work = "proved" /\ hour >= proved + 192)
          /\ work' = "expired" /\ terminal' = hour /\ everTerminal' = TRUE
          /\ UNCHANGED <<hour, custody, settled, executed, captured, proved, lateRecovery,
                         duplicateRecovery, capacityLoss, posted, pending, requests, restarts>>
Collect == /\ work \in Terminal /\ hour >= terminal + TombstoneHours
           /\ work' = "none"
           /\ UNCHANGED <<hour, custody, settled, executed, captured, proved, terminal,
                          everTerminal, lateRecovery, duplicateRecovery, capacityLoss, posted,
                          pending, requests, restarts>>
Capacity == /\ ~KeepLive /\ work \in Live /\ work' = "none" /\ capacityLoss' = TRUE
            /\ UNCHANGED <<hour, custody, settled, executed, captured, proved, terminal,
                           everTerminal, lateRecovery, duplicateRecovery, posted, pending,
                           requests, restarts>>
Sweep == /\ pending /\ hour >= 168 /\ pending' = FALSE
         /\ UNCHANGED <<hour, custody, settled, executed, work, captured, proved, terminal,
                        everTerminal, lateRecovery, duplicateRecovery, capacityLoss, posted,
                        requests, restarts>>
Restart == /\ restarts < 2 /\ restarts' = restarts + 1
           /\ UNCHANGED <<hour, custody, settled, executed, work, captured, proved, terminal,
                          everTerminal, lateRecovery, duplicateRecovery, capacityLoss, posted,
                          pending, requests>>

Next == Tick \/ Record \/ Ack \/ Recover \/ Post \/ Prove \/ Apply \/ Expire \/ Collect
        \/ Capacity \/ Sweep \/ Restart
Spec == Init /\ [][Next]_vars
CustodyHandoff == (custody \/ settled) => (custody \/ work # "none" \/ (ReadRegistry /\ settled))
RecoveryWithinWindow == ~lateRecovery
NoTombstoneResurrection == ~duplicateRecovery
LiveSurvivesCapacity == ~capacityLoss
NoReactionBeforeProof == requests > 0 => posted
OneReactionAcrossRestarts == requests <= 1
=============================================================================
