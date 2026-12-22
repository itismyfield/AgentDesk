---------------------- MODULE ChatCardInteraction ----------------------
EXTENDS Naturals
VARIABLES status, delivery_state, revision, displayed_revision, delivery_count,
          winners, running, saved, blocked, violation, uncertain
card == <<status, delivery_state, revision, displayed_revision, delivery_count, winners>>
vars == <<card, running, saved, blocked, violation, uncertain>>
Init ==
    /\ status = "active" /\ delivery_state = "idle"
    /\ revision = 0 /\ displayed_revision = 0
    /\ delivery_count = [o \in 1..2 |-> 0]
    /\ winners = [r \in 0..1 |-> 0]
    /\ running = TRUE /\ saved = card /\ blocked = FALSE
    /\ violation = FALSE /\ uncertain = 0

Click(r, permitted, live, enabled) ==
    /\ running
    /\ IF permitted /\ live /\ enabled /\ status = "active"
          /\ r = revision /\ r = displayed_revision /\ r < 2
          /\ delivery_state \in {"idle","confirmed"}
       THEN /\ revision' = r + 1
            /\ winners' = [winners EXCEPT ![r] = @ + 1]
            /\ delivery_state' = "pending"
            /\ violation' = (~permitted \/ ~live \/ ~enabled \/ status # "active" \/ r # revision)
            /\ UNCHANGED <<displayed_revision, delivery_count, status>>
       ELSE UNCHANGED <<card, violation>>
    /\ UNCHANGED <<running, saved, blocked, uncertain>>

Dispatch ==
    /\ running /\ delivery_state = "pending"
    /\ delivery_state' = "unknown" /\ uncertain' = revision
    /\ blocked' \in BOOLEAN
    /\ \E n \in 0..1:
          /\ n = 0 => blocked'
          /\ delivery_count' = [delivery_count EXCEPT ![revision] = @ + n]
    /\ UNCHANGED <<status, revision, displayed_revision, winners, running, saved, violation>>
Confirm ==
    /\ running /\ delivery_state = "unknown" /\ ~blocked
    /\ delivery_state' = "confirmed" /\ status' \in {"active","closed"}
    /\ UNCHANGED <<revision, displayed_revision, delivery_count, winners, running, saved, blocked, violation, uncertain>>
Edit ==
    /\ running /\ delivery_state = "confirmed"
    /\ displayed_revision' = revision
    /\ UNCHANGED <<status, delivery_state, revision, delivery_count, winners, running, saved, blocked, violation, uncertain>>
Crash ==
    /\ running /\ running' = FALSE /\ saved' = card
    /\ blocked' = (delivery_state = "unknown")
    /\ UNCHANGED <<card, violation, uncertain>>
Restart ==
    /\ ~running /\ running' = TRUE /\ UNCHANGED card
    /\ UNCHANGED <<saved, blocked, violation, uncertain>>
Next == (\E r \in 0..2, p,l,e \in BOOLEAN: Click(r,p,l,e))
        \/ Dispatch \/ Confirm \/ Edit \/ Crash \/ Restart
AtMostOnceSessionDelivery == \A o \in 1..2: delivery_count[o] <= 1
SingleWinnerPerRevision == \A r \in 0..1: winners[r] <= 1
NoUnknownNewOrigin == delivery_state = "unknown" => revision = uncertain
NoExpiredOrUnauthorizedAccept == ~violation
RestartPreservesActiveCard == ~running => saved = card
=============================================================================
