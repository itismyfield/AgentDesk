-------------------- MODULE RestoredQueuedCommand --------------------
CONSTANT Mode
VARIABLES receipt, ended, settled
vars == <<receipt, ended, settled>>

\* The restored parent prefix contains the exact enqueue, bare remove and command.
Init == /\ receipt = FALSE /\ ended = FALSE /\ settled = FALSE
ObserveCommand == /\ Mode = "After" /\ ~receipt
                  /\ (receipt' = TRUE) /\ UNCHANGED <<ended, settled>>
CloseRun == /\ ~ended /\ (ended' = TRUE) /\ UNCHANGED <<receipt, settled>>
SettleBoot == /\ receipt /\ ended /\ ~settled
              /\ (settled' = TRUE) /\ UNCHANGED <<receipt, ended>>
Next == ObserveCommand \/ CloseRun \/ SettleBoot \/ (UNCHANGED vars)
Spec == Init /\ [][Next]_vars /\ WF_vars(ObserveCommand) /\ WF_vars(SettleBoot)

NoEarlyRelease == settled => receipt /\ ended
EndedInputSettles == ended ~> settled
=====================================================================
