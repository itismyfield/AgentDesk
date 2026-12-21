------------------------- MODULE AgyThinkingTranslate -------------------------
EXTENDS Naturals

CONSTANTS PersistTranslation, DropLate, WaitForTranslation
VARIABLES turn, card, translated, job, edits, damage, atSeal, bodyDone

vars == <<turn, card, translated, job, edits, damage, atSeal, bodyDone>>

Init ==
    /\ turn = "Open"
    /\ card = "Absent"
    /\ translated = FALSE
    /\ job = "Idle"
    /\ edits = 0
    /\ damage = FALSE
    /\ atSeal = FALSE
    /\ bodyDone = FALSE

QueueEn ==
    /\ turn = "Open"
    /\ card = "Absent"
    /\ card' = "EnPending"
    /\ job' \in {"Idle", "InFlight"}
    /\ UNCHANGED <<turn, translated, edits, damage, atSeal, bodyDone>>

PostEnConfirm ==
    /\ card \in {"EnPending", "EnPendingKoDesired"}
    /\ card' = IF card = "EnPending" THEN "EnPosted" ELSE "KoEditPending"
    /\ UNCHANGED <<turn, translated, job, edits, damage, atSeal, bodyDone>>

TranslateDone ==
    /\ job = "InFlight"
    /\ job' \in {"ArrivedValid", "ArrivedInvalid", "Failed"}
    /\ UNCHANGED <<turn, card, translated, edits, damage, atSeal, bodyDone>>

ApplyValid ==
    /\ turn = "Open"
    /\ job = "ArrivedValid"
    /\ card \in {"EnPending", "EnPosted"}
    /\ translated' = PersistTranslation
    /\ job' = "Idle"
    /\ card' = IF card = "EnPending" THEN "EnPendingKoDesired" ELSE "KoEditPending"
    /\ UNCHANGED <<turn, edits, damage, atSeal, bodyDone>>

Discard ==
    /\ \/ job \in {"ArrivedInvalid", "Failed"}
       \/ /\ turn = "Sealed"
          /\ job = "ArrivedValid"
    /\ job' = "Idle"
    /\ damage' = (damage \/ (job = "ArrivedValid" /\ ~DropLate))
    /\ UNCHANGED <<turn, card, translated, edits, atSeal, bodyDone>>

EditKoConfirm ==
    /\ card = "KoEditPending"
    /\ card' = "KoPosted"
    /\ edits' = edits + 1
    /\ UNCHANGED <<turn, translated, job, damage, atSeal, bodyDone>>

RecaptureOrRestart ==
    /\ turn = "Open"
    /\ card = "KoPosted"
    /\ card' = IF translated THEN "KoPosted" ELSE "EnPosted"
    /\ UNCHANGED <<turn, translated, job, edits, damage, atSeal, bodyDone>>

SealTurn ==
    /\ turn = "Open"
    /\ card # "Absent"
    /\ (~WaitForTranslation \/ job = "Idle")
    /\ turn' = "Sealed"
    /\ atSeal' = translated
    /\ UNCHANGED <<card, translated, job, edits, damage, bodyDone>>

CompleteBody ==
    /\ turn = "Sealed"
    /\ card \in {"EnPosted", "KoPosted"}
    /\ ~bodyDone
    /\ bodyDone' = TRUE
    /\ UNCHANGED <<turn, card, translated, job, edits, damage, atSeal>>

Next ==
    \/ QueueEn
    \/ PostEnConfirm
    \/ TranslateDone
    \/ ApplyValid
    \/ Discard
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

AtMostOneEdit == edits <= 1
NoEnglishRevert == edits > 0 => card = "KoPosted"
NoDamageOnLateArrival == ~damage
NoMutationAfterSeal == turn = "Sealed" => translated = atSeal
TurnFinishesWithoutTranslation == (card # "Absent") ~> bodyDone

=============================================================================
