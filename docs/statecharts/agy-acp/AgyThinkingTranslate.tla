------------------------- MODULE AgyThinkingTranslate -------------------------
EXTENDS Naturals

CONSTANTS PersistTranslation, StartAtTerminal, LateMode, WaitForTranslation
VARIABLES turn, card, translated, job, edits, damage, atSeal, bodyDone, receiptMatches

vars == <<turn, card, translated, job, edits, damage, atSeal, bodyDone, receiptMatches>>

Init ==
    /\ turn = "Open"
    /\ card = "Absent"
    /\ translated = FALSE
    /\ job = "Idle"
    /\ edits = 0
    /\ damage = FALSE
    /\ atSeal = FALSE
    /\ bodyDone = FALSE
    /\ receiptMatches = FALSE

QueueEn ==
    /\ turn = "Open"
    /\ card = "Absent"
    /\ card' = "EnPending"
    /\ job' \in {"Idle", "Needed", "InFlight"}
    /\ UNCHANGED <<turn, translated, edits, damage, atSeal, bodyDone, receiptMatches>>

PostEnConfirm ==
    /\ card \in {"EnPending", "EnPendingKoDesired"}
    /\ card' = IF card = "EnPending" THEN "EnPosted" ELSE "KoEditPending"
    /\ UNCHANGED <<turn, translated, job, edits, damage, atSeal, bodyDone, receiptMatches>>

TranslateDone ==
    /\ job = "InFlight"
    /\ job' \in {"ArrivedValid", "ArrivedInvalid", "Failed"}
    /\ UNCHANGED <<turn, card, translated, edits, damage, atSeal, bodyDone, receiptMatches>>

ApplyValid ==
    /\ turn = "Open"
    /\ job = "ArrivedValid"
    /\ card \in {"EnPending", "EnPosted"}
    /\ translated' = PersistTranslation
    /\ job' = "Idle"
    /\ card' = IF card = "EnPending" THEN "EnPendingKoDesired" ELSE "KoEditPending"
    /\ UNCHANGED <<turn, edits, damage, atSeal, bodyDone, receiptMatches>>

Discard ==
    /\ job \in {"ArrivedInvalid", "Failed"}
    /\ job' = IF turn = "Open" THEN "Needed" ELSE "Idle"
    /\ UNCHANGED <<turn, card, translated, edits, damage, atSeal, bodyDone, receiptMatches>>

FinishLate ==
    /\ bodyDone
    /\ job = "ArrivedValid"
    /\ card = "EnPosted"
    /\ job' = "Idle"
    /\ LET patch == receiptMatches /\ LateMode = "Receipt"
       IN /\ card' = IF patch THEN "KoPosted" ELSE card
          /\ edits' = IF patch THEN edits + 1 ELSE edits
    /\ damage' = (damage \/ (receiptMatches /\ LateMode = "Journal"))
    /\ UNCHANGED <<turn, translated, atSeal, bodyDone, receiptMatches>>

EditKoConfirm ==
    /\ card = "KoEditPending"
    /\ card' = "KoPosted"
    /\ edits' = edits + 1
    /\ UNCHANGED <<turn, translated, job, damage, atSeal, bodyDone, receiptMatches>>

RecaptureOrRestart ==
    /\ turn = "Open"
    /\ card \in {"EnPosted", "KoPosted"}
    /\ card' = IF card = "KoPosted" /\ ~translated THEN "EnPosted" ELSE card
    /\ job' = IF card = "EnPosted" /\ job \in {"InFlight", "ArrivedValid"}
               THEN "Needed" ELSE job
    /\ UNCHANGED <<turn, translated, edits, damage, atSeal, bodyDone, receiptMatches>>

SealTurn ==
    /\ turn = "Open"
    /\ card # "Absent"
    /\ (~WaitForTranslation \/ job # "InFlight")
    /\ turn' = "Sealed"
    /\ atSeal' = translated
    /\ job' = IF StartAtTerminal /\ job = "Needed" THEN "InFlight" ELSE job
    /\ UNCHANGED <<card, translated, edits, damage, bodyDone, receiptMatches>>

CompleteBody ==
    /\ turn = "Sealed"
    /\ card \in {"EnPosted", "KoPosted"}
    /\ ~bodyDone
    /\ bodyDone' = TRUE
    /\ receiptMatches' \in BOOLEAN
    /\ UNCHANGED <<turn, card, translated, job, edits, damage, atSeal>>

Next ==
    \/ QueueEn
    \/ PostEnConfirm
    \/ TranslateDone
    \/ ApplyValid
    \/ Discard
    \/ FinishLate
    \/ EditKoConfirm
    \/ RecaptureOrRestart
    \/ SealTurn
    \/ CompleteBody

Spec ==
    /\ Init
    /\ [][Next]_vars
    /\ WF_vars(PostEnConfirm)
    /\ WF_vars(EditKoConfirm)
    /\ WF_vars(SealTurn)
    /\ WF_vars(CompleteBody)
    /\ WF_vars(FinishLate)

AtMostOneEdit == edits <= 1
NoEnglishRevert == edits > 0 => card = "KoPosted"
NoDamageOnLateArrival == ~damage
NoMutationAfterSeal == turn = "Sealed" => translated = atSeal
TerminalRequestsEligibleCard == turn = "Sealed" => job # "Needed"
MatchedLateReceiptGetsKorean ==
    (bodyDone /\ job = "ArrivedValid" /\ card = "EnPosted" /\ receiptMatches)
    ~> (card = "KoPosted")
TurnFinishesWithoutTranslation == (card # "Absent") ~> bodyDone

=============================================================================
