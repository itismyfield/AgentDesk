-------------------- MODULE RestoredQueuedCommand --------------------
CONSTANT Mode
VARIABLES command, receipt, ended, settled
vars == <<command, receipt, ended, settled>>

\* A bare remove can be followed by a command or a terminal record without a command.
Init == /\ command \in BOOLEAN /\ receipt = FALSE /\ ended = FALSE /\ settled = FALSE
ObserveCommand == /\ Mode = "After" /\ command /\ ~receipt
                  /\ (receipt' = TRUE) /\ UNCHANGED <<command, ended, settled>>
CloseRun == /\ ~ended /\ (ended' = TRUE) /\ UNCHANGED <<command, receipt, settled>>
SettleBoot == /\ (receipt \/ ~command) /\ ended /\ ~settled
              /\ (settled' = TRUE) /\ UNCHANGED <<command, receipt, ended>>
Next == ObserveCommand \/ CloseRun \/ SettleBoot \/ (UNCHANGED vars)
Spec == Init /\ [][Next]_vars /\ WF_vars(ObserveCommand) /\ WF_vars(SettleBoot)

NoEarlyRelease == settled => ended /\ (receipt \/ ~command)
EndedInputSettles == ended ~> settled
=====================================================================
