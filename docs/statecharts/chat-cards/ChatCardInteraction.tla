---------------------- MODULE ChatCardInteraction ----------------------
EXTENDS Naturals
VARIABLES status, delivery_state, revision, displayed_revision, delivery_count,
          winners, running, saved, expired, violation, uncertain
card == <<status, delivery_state, revision, displayed_revision, delivery_count, winners>>
vars == <<card, running, saved, expired, violation, uncertain>>
Init ==
    /\ status = "active" /\ delivery_state = "idle"
    /\ revision = 0 /\ displayed_revision = 0
    /\ delivery_count = [o \in 1..2 |-> 0]
    /\ winners = [r \in 0..1 |-> 0]
    /\ running = TRUE /\ saved = card /\ expired = FALSE
    /\ violation = FALSE /\ uncertain = 0

Click(r, permitted, live, enabled) ==
    /\ running
    /\ IF ~expired /\ permitted /\ live /\ enabled /\ status = "active"
          /\ r = revision /\ r = displayed_revision /\ r < 2
          /\ delivery_state \in {"idle","confirmed"}
       THEN /\ revision' = r + 1
            /\ winners' = [winners EXCEPT ![r] = @ + 1]
            /\ delivery_state' = "pending"
            /\ violation' = (expired \/ ~permitted \/ ~live \/ ~enabled \/ status # "active" \/ r # revision)
            /\ UNCHANGED <<displayed_revision, delivery_count, status>>
       ELSE UNCHANGED <<card, violation>>
    /\ UNCHANGED <<running, saved, expired, uncertain>>

Dispatch ==
    /\ running /\ ~expired /\ delivery_state = "pending"
    /\ \E result \in {"refused", "lost", "unknown", "confirmed", "rejected"}:
        /\ delivery_state' = CASE result \in {"refused","lost"} -> "pending"
              [] result = "rejected" -> IF delivery_count[revision] = 0 THEN "idle" ELSE "unknown"
              [] OTHER -> result
        /\ uncertain' = IF delivery_state' = "unknown" THEN revision ELSE uncertain
        /\ IF result = "confirmed" THEN status' \in {"active","closed"} ELSE status' = status
        /\ \E accepted \in BOOLEAN:
            /\ result \in {"refused","rejected"} => ~accepted
            /\ result = "confirmed" => accepted
            /\ IF accepted /\ delivery_count[revision] = 0
               THEN delivery_count' = [delivery_count EXCEPT ![revision] = @ + 1]
               ELSE UNCHANGED delivery_count
    /\ UNCHANGED <<revision, displayed_revision, winners, running, saved, expired, violation>>
Expire ==
    /\ running /\ expired' = TRUE
    /\ UNCHANGED <<card, running, saved, violation, uncertain>>
Edit ==
    /\ running /\ ~expired /\ delivery_state # "pending" /\ displayed_revision < revision
    /\ \/ /\ displayed_revision' = revision /\ UNCHANGED <<status, expired>>
       \/ /\ status' = "closed" /\ expired' = TRUE /\ UNCHANGED displayed_revision
    /\ UNCHANGED <<delivery_state, revision, delivery_count, winners, running, saved, violation, uncertain>>
Crash ==
    /\ running /\ running' = FALSE /\ saved' = card
    /\ UNCHANGED expired
    /\ UNCHANGED <<card, violation, uncertain>>
Restart ==
    /\ ~running /\ running' = TRUE /\ UNCHANGED card
    /\ UNCHANGED <<saved, expired, violation, uncertain>>
Next == (\E r \in 0..2, p,l,e \in BOOLEAN: Click(r,p,l,e))
        \/ Dispatch \/ Expire \/ Edit \/ Crash \/ Restart
AtMostOnceSessionDelivery == \A o \in 1..2: delivery_count[o] <= 1
SingleWinnerPerRevision == \A r \in 0..1: winners[r] <= 1
NoUnknownNewOrigin == uncertain # 0 => revision = uncertain /\ delivery_state = "unknown"
NoExpiredOrUnauthorizedAccept == ~violation
RevivedOnlyIfUndelivered == delivery_state = "idle" /\ revision > 0 => delivery_count[revision] = 0
RestartPreservesActiveCard == ~running => saved = card
=============================================================================
