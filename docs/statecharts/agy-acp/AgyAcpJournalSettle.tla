------------------------------ MODULE AgyAcpJournalSettle ------------------------------
EXTENDS Naturals

CONSTANTS CloseOrphan, DurableAttempt

VARIABLES up, mailbox, sealed, stage, attempt, posted, session, crashed,
          owner, launching, card, clearEvidence, candidate

vars == <<up, mailbox, sealed, stage, attempt, posted, session, crashed,
          owner, launching, card, clearEvidence, candidate>>

Unsealed == {0}
Terminal == stage \in {"Complete", "Cleared"}
Orphaned == owner \in {"Absent", "Legacy", "Retired", "Successor", "RetiredOtherTurn"}
BootEvidence == {"Bound", "Pending", "Unknown", "Absent", "Legacy", "Retired", "Successor", "RetiredOtherTurn"}
StaleOwnedProjection == stage = "Cleared" /\ owner = "Retired" /\ session[1] = "active"

Init ==
    /\ up = TRUE /\ mailbox = TRUE /\ sealed = Unsealed /\ stage = "Open"
    /\ attempt = "none" /\ posted = 0 /\ card = "none"
    /\ session = <<"active", {}>> /\ crashed = FALSE
    /\ owner = "Bound" /\ launching = FALSE /\ clearEvidence = {} /\ candidate = FALSE

Crash ==
    /\ up /\ ~crashed /\ (~Terminal \/ StaleOwnedProjection)
    /\ up' = FALSE /\ mailbox' = FALSE /\ crashed' = TRUE
    /\ attempt' = IF DurableAttempt THEN attempt ELSE "none"
    /\ candidate' = FALSE
    /\ IF ~Terminal /\ sealed = Unsealed
       THEN /\ owner' \in BootEvidence
            /\ launching' \in BOOLEAN
       ELSE UNCHANGED <<owner, launching>>
    /\ UNCHANGED <<sealed, stage, posted, session, card, clearEvidence>>

Boot ==
    /\ ~up /\ up' = TRUE
    /\ UNCHANGED <<mailbox, sealed, stage, attempt, posted, session, crashed,
                   owner, launching, card, clearEvidence, candidate>>

ResolveBootEvidence ==
    /\ up /\ crashed /\ ~Terminal /\ sealed = Unsealed
    /\ launching \/ owner \in {"Pending", "Unknown"}
    /\ owner' \in {"Bound", "Absent"}
    /\ launching' = FALSE
    /\ UNCHANGED <<up, mailbox, sealed, stage, attempt, posted, session, crashed,
                   card, clearEvidence, candidate>>

CaptureCard ==
    /\ up /\ mailbox /\ stage = "Open" /\ card = "none"
    /\ card' = "pending"
    /\ UNCHANGED <<up, mailbox, sealed, stage, attempt, posted, session, crashed,
                   owner, launching, clearEvidence, candidate>>

PostCard ==
    /\ up /\ mailbox /\ stage = "Open" /\ card = "pending"
    /\ card' = "receipt"
    /\ UNCHANGED <<up, mailbox, sealed, stage, attempt, posted, session, crashed,
                   owner, launching, clearEvidence, candidate>>

LiveSeal ==
    /\ up /\ mailbox /\ stage = "Open"
    /\ sealed' \in {{1}, {1, 2}} /\ stage' = "Footer"
    /\ UNCHANGED <<up, mailbox, attempt, posted, session, crashed,
                   owner, launching, card, clearEvidence, candidate>>

RecoverUnsealed ==
    /\ up /\ ~mailbox /\ stage = "Open" /\ owner = "Bound" /\ ~launching
    /\ sealed' = {} /\ stage' = "Footer"
    /\ UNCHANGED <<up, mailbox, attempt, posted, session, crashed,
                   owner, launching, card, clearEvidence, candidate>>

CloseJournal ==
    /\ stage' = "Cleared" /\ attempt' = "none" /\ mailbox' = FALSE
    /\ card' = IF card = "receipt" THEN "receipt" ELSE "none"
    /\ clearEvidence' = {<<posted, card'>>}
    /\ UNCHANGED <<up, sealed, posted, session, crashed, launching, candidate>>

ClearOpen ==
    /\ up /\ ~Terminal /\ ~launching /\ (owner = "Bound" \/ Orphaned)
    /\ owner' = IF owner = "Bound" THEN "Retired" ELSE owner
    /\ CloseJournal

BootCloseOrphan ==
    /\ CloseOrphan /\ up /\ crashed /\ ~mailbox /\ stage = "Open" /\ Orphaned /\ ~launching
    /\ UNCHANGED owner
    /\ CloseJournal

ReadRetiredProjection ==
    /\ up /\ StaleOwnedProjection /\ ~mailbox /\ ~launching /\ ~candidate
    /\ candidate' = TRUE
    /\ UNCHANGED <<up, mailbox, sealed, stage, attempt, posted, session, crashed,
                   owner, launching, card, clearEvidence>>

ReplaceProjectionRow ==
    /\ up /\ StaleOwnedProjection /\ candidate
    /\ owner' \in {"Successor", "Unknown", "RetiredOtherTurn"}
    /\ UNCHANGED <<up, mailbox, sealed, stage, attempt, posted, session, crashed,
                   launching, card, clearEvidence, candidate>>

ReconcileCleared ==
    /\ up /\ stage = "Cleared" /\ candidate
    /\ session' = IF StaleOwnedProjection /\ ~mailbox /\ ~launching
                   THEN <<"disconnected", {}>> ELSE session
    /\ candidate' = FALSE
    /\ UNCHANGED <<up, mailbox, sealed, stage, attempt, posted, crashed,
                   owner, launching, card, clearEvidence>>

Prepare ==
    /\ up /\ stage = "Footer" /\ attempt = "none" /\ posted = 0
    /\ attempt' = "prepared"
    /\ UNCHANGED <<up, mailbox, sealed, stage, posted, session, crashed,
                   owner, launching, card, clearEvidence, candidate>>

RepostUnrecorded ==
    /\ up /\ stage = "Footer" /\ attempt = "none" /\ posted > 0
    /\ attempt' = "prepared"
    /\ UNCHANGED <<up, mailbox, sealed, stage, posted, session, crashed,
                   owner, launching, card, clearEvidence, candidate>>

HandOffAndPost ==
    /\ up /\ stage = "Footer" /\ attempt = "prepared"
    /\ attempt' = "handed" /\ posted' = posted + 1
    /\ UNCHANGED <<up, mailbox, sealed, stage, session, crashed,
                   owner, launching, card, clearEvidence, candidate>>

ConfirmFromHistory ==
    /\ up /\ stage = "Footer" /\ attempt = "handed" /\ posted > 0
    /\ attempt' = "none" /\ stage' = "Settle"
    /\ UNCHANGED <<up, mailbox, sealed, posted, session, crashed,
                   owner, launching, card, clearEvidence, candidate>>

SettleSession ==
    /\ up /\ stage = "Settle" /\ sealed # Unsealed
    /\ session' = <<"idle", sealed>> /\ stage' = "Release"
    /\ UNCHANGED <<up, mailbox, sealed, attempt, posted, crashed,
                   owner, launching, card, clearEvidence, candidate>>

ReleaseLease ==
    /\ up /\ stage = "Release"
    /\ mailbox' = FALSE /\ stage' = "Queue"
    /\ UNCHANGED <<up, sealed, attempt, posted, session, crashed,
                   owner, launching, card, clearEvidence, candidate>>

WakeQueue ==
    /\ up /\ stage = "Queue" /\ stage' = "Complete"
    /\ UNCHANGED <<up, mailbox, sealed, attempt, posted, session, crashed,
                   owner, launching, card, clearEvidence, candidate>>

Next ==
    \/ Crash \/ Boot \/ ResolveBootEvidence \/ CaptureCard \/ PostCard \/ LiveSeal \/ RecoverUnsealed
    \/ ClearOpen \/ BootCloseOrphan \/ ReadRetiredProjection \/ ReplaceProjectionRow \/ ReconcileCleared
    \/ Prepare \/ RepostUnrecorded \/ HandOffAndPost \/ ConfirmFromHistory
    \/ SettleSession \/ ReleaseLease \/ WakeQueue

Spec ==
    /\ Init /\ [][Next]_vars
    /\ WF_vars(Boot) /\ WF_vars(ResolveBootEvidence)
    /\ WF_vars(LiveSeal) /\ WF_vars(RecoverUnsealed) /\ WF_vars(BootCloseOrphan) /\ WF_vars(Prepare)
    /\ WF_vars(RepostUnrecorded) /\ WF_vars(HandOffAndPost) /\ WF_vars(ConfirmFromHistory)
    /\ WF_vars(SettleSession) /\ WF_vars(ReleaseLease) /\ WF_vars(WakeQueue)
    /\ WF_vars(ReadRetiredProjection) /\ WF_vars(ReconcileCleared)

TypeOK ==
    /\ stage \in {"Open", "Footer", "Settle", "Release", "Queue", "Complete", "Cleared"}
    /\ attempt \in {"none", "prepared", "handed"}
    /\ posted \in 0..2 /\ owner \in BootEvidence /\ launching \in BOOLEAN
    /\ card \in {"none", "pending", "receipt"} /\ candidate \in BOOLEAN

NoDuplicatePost == posted <= 1

ClearedNeverReposts == clearEvidence # {} => stage = "Cleared" /\ <<posted, card>> \in clearEvidence

TerminalIsSettled ==
    /\ stage = "Complete" => session = <<"idle", sealed>> /\ ~mailbox /\ posted >= 1
    /\ stage = "Cleared" => ~mailbox /\ attempt = "none" /\ card # "pending" /\ ~launching

ClearedProjectionFenced ==
    /\ session = <<"disconnected", {}>> => stage = "Cleared" /\ owner = "Retired"
    /\ stage = "Cleared" /\ owner # "Retired" => session = <<"active", {}>>

EventuallySettled == <>Terminal

EventuallyReconciled == StaleOwnedProjection ~> ~StaleOwnedProjection

==============================================================================
