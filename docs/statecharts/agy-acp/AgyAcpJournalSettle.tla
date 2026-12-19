------------------------------ MODULE AgyAcpJournalSettle ------------------------------
EXTENDS Naturals

CONSTANTS Key, RowWritten, DurableAttempt

VARIABLES up, mailbox, sealed, stage, attempt, posted, row, session, crashed

vars == <<up, mailbox, sealed, stage, attempt, posted, row, session, crashed>>

Unsealed == {0}

Init ==
    /\ up = TRUE /\ mailbox = TRUE /\ sealed = Unsealed /\ stage = "Open"
    /\ attempt = "none" /\ posted = 0 /\ row = RowWritten
    /\ session = <<"active", {}>> /\ crashed = FALSE

Restarted == ~mailbox /\ sealed = Unsealed

Found == IF Key = "row" THEN row ELSE TRUE

Crash ==
    /\ up /\ ~crashed /\ stage # "Complete"
    /\ up' = FALSE /\ mailbox' = FALSE /\ crashed' = TRUE
    /\ attempt' = IF DurableAttempt THEN attempt ELSE "none"
    /\ UNCHANGED <<sealed, stage, posted, row, session>>

Boot ==
    /\ ~up /\ up' = TRUE
    /\ UNCHANGED <<mailbox, sealed, stage, attempt, posted, row, session, crashed>>

LiveSeal ==
    /\ up /\ mailbox /\ sealed = Unsealed
    /\ sealed' \in {{1}, {1, 2}} /\ stage' = "Footer"
    /\ UNCHANGED <<up, mailbox, attempt, posted, row, session, crashed>>

RecoverUnsealed ==
    /\ up /\ Restarted /\ Found
    /\ sealed' = {} /\ stage' = "Footer"
    /\ UNCHANGED <<up, mailbox, attempt, posted, row, session, crashed>>

Prepare ==
    /\ up /\ stage = "Footer" /\ attempt = "none" /\ posted = 0
    /\ attempt' = "prepared"
    /\ UNCHANGED <<up, mailbox, sealed, stage, posted, row, session, crashed>>

RepostUnrecorded ==
    /\ up /\ stage = "Footer" /\ attempt = "none" /\ posted > 0
    /\ attempt' = "prepared"
    /\ UNCHANGED <<up, mailbox, sealed, stage, posted, row, session, crashed>>

HandOffAndPost ==
    /\ up /\ stage = "Footer" /\ attempt = "prepared"
    /\ attempt' = "handed" /\ posted' = posted + 1
    /\ UNCHANGED <<up, mailbox, sealed, stage, row, session, crashed>>

ConfirmFromHistory ==
    /\ up /\ stage = "Footer" /\ attempt = "handed" /\ posted > 0
    /\ attempt' = "none" /\ stage' = "Settle"
    /\ UNCHANGED <<up, mailbox, sealed, posted, row, session, crashed>>

SettleSession ==
    /\ up /\ stage = "Settle" /\ sealed # Unsealed
    /\ session' = <<"idle", sealed>> /\ row' = FALSE /\ stage' = "Release"
    /\ UNCHANGED <<up, mailbox, sealed, attempt, posted, crashed>>

ReleaseLease ==
    /\ up /\ stage = "Release"
    /\ mailbox' = FALSE /\ stage' = "Queue"
    /\ UNCHANGED <<up, sealed, attempt, posted, row, session, crashed>>

WakeQueue ==
    /\ up /\ stage = "Queue"
    /\ stage' = "Complete"
    /\ UNCHANGED <<up, mailbox, sealed, attempt, posted, row, session, crashed>>

Next ==
    \/ Crash \/ Boot \/ LiveSeal \/ RecoverUnsealed
    \/ Prepare \/ RepostUnrecorded \/ HandOffAndPost \/ ConfirmFromHistory
    \/ SettleSession \/ ReleaseLease \/ WakeQueue

Spec ==
    /\ Init /\ [][Next]_vars
    /\ WF_vars(Boot) /\ WF_vars(LiveSeal) /\ WF_vars(RecoverUnsealed) /\ WF_vars(Prepare)
    /\ WF_vars(RepostUnrecorded) /\ WF_vars(HandOffAndPost) /\ WF_vars(ConfirmFromHistory)
    /\ WF_vars(SettleSession) /\ WF_vars(ReleaseLease) /\ WF_vars(WakeQueue)

TypeOK ==
    /\ stage \in {"Open", "Footer", "Settle", "Release", "Queue", "Complete"}
    /\ attempt \in {"none", "prepared", "handed"}
    /\ posted \in 0..2

NoDuplicatePost == posted <= 1

CompleteIsSettled == stage = "Complete" => session = <<"idle", sealed>> /\ ~mailbox /\ posted >= 1

EventuallySettled == <>(stage = "Complete")

==============================================================================
