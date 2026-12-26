---------------------- MODULE ChatCardInteraction ----------------------
EXTENDS Naturals
CONSTANT OneShot
VARIABLES status, delivery_state, revision, displayed_revision, delivery_count,
          winners, running, saved, expired, violation, uncertain, authorized, ledger, revived
card == <<status, delivery_state, revision, displayed_revision, delivery_count, winners, ledger>>
history == <<uncertain, revived>>
vars == <<card, running, saved, expired, violation, history, authorized>>
Init ==
    /\ status = "active" /\ delivery_state = "idle"
    /\ revision = 0 /\ displayed_revision = 0
    /\ delivery_count = [o \in 1..2 |-> 0]
    /\ winners = [r \in 0..1 |-> 0]
    /\ ledger = [o \in 1..2 |-> "empty"] /\ authorized = {}
    /\ running = TRUE /\ saved = card /\ expired = FALSE
    /\ violation = FALSE /\ uncertain = 0 /\ revived = {}

Click(r, permitted, live, enabled) ==
    /\ running
    /\ IF ~expired /\ permitted /\ live /\ enabled /\ status = "active"
          /\ r = revision /\ r = displayed_revision /\ r < 2
          /\ delivery_state \in {"idle","confirmed"}
       THEN /\ revision' = r + 1
            /\ winners' = [winners EXCEPT ![r] = @ + 1]
            /\ delivery_state' = "pending"
            /\ violation' = (expired \/ ~permitted \/ ~live \/ ~enabled \/ status # "active" \/ r # revision)
            /\ UNCHANGED <<displayed_revision, delivery_count, status, ledger>>
       ELSE UNCHANGED <<card, violation>>
    /\ UNCHANGED <<running, saved, expired, history, authorized>>

Pending == running /\ ~expired /\ delivery_state = "pending"
Authorize ==
    /\ Pending /\ authorized' = authorized \cup {revision}
    /\ UNCHANGED <<card, running, saved, expired, violation, history>>
Claim(o, decision) ==
    /\ running
    /\ IF decision = "admitting" THEN o \in authorized ELSE Pending /\ o = revision
    /\ ledger' = IF ledger[o] = "empty" THEN [ledger EXCEPT ![o] = decision] ELSE ledger
    /\ UNCHANGED <<status, delivery_state, revision, displayed_revision, delivery_count, winners,
                   running, saved, expired, violation, history, authorized>>
Deliver(o) ==
    /\ running /\ ledger[o] = "admitting"
    /\ \E result \in {"refused","unknown","confirmed"}, accepted \in BOOLEAN:
        /\ result = "refused" => ~accepted
        /\ result = "confirmed" => accepted
        /\ ledger' = [ledger EXCEPT ![o] = result]
        /\ delivery_count' = IF accepted THEN [delivery_count EXCEPT ![o] = @ + 1] ELSE delivery_count
    /\ UNCHANGED <<status, delivery_state, revision, displayed_revision, winners,
                   running, saved, expired, violation, history, authorized>>
Replay ==
    /\ Pending /\ ledger[revision] \in {"refused","unknown","confirmed"}
    /\ delivery_state' = IF ledger[revision] = "refused" THEN "idle" ELSE ledger[revision]
    /\ uncertain' = IF delivery_state' = "unknown" THEN revision ELSE uncertain
    /\ revived' = IF delivery_state' = "idle" THEN revived \cup {revision} ELSE revived
    /\ status' = IF OneShot /\ delivery_state' = "confirmed" THEN "closed" ELSE status
    /\ displayed_revision' = revision - 1
    /\ UNCHANGED <<revision, delivery_count, winners, running, saved, expired, violation, authorized, ledger>>
Expire ==
    /\ running /\ expired' = TRUE
    /\ UNCHANGED <<card, running, saved, violation, history, authorized>>
Edit ==
    /\ running /\ ~expired /\ displayed_revision < revision
    /\ \/ /\ displayed_revision' = revision /\ UNCHANGED <<status, expired>>
       \/ /\ delivery_state # "pending" /\ status' = "closed" /\ expired' = TRUE /\ UNCHANGED displayed_revision
    /\ UNCHANGED <<delivery_state, revision, delivery_count, winners, running, saved,
                   violation, history, authorized, ledger>>
Crash ==
    /\ running /\ running' = FALSE /\ saved' = card
    /\ UNCHANGED <<card, expired, violation, history, authorized>>
Restart ==
    /\ ~running /\ running' = TRUE /\ UNCHANGED card
    /\ UNCHANGED <<saved, expired, violation, history, authorized>>
Next == (\E r \in 0..2, p,l,e \in BOOLEAN: Click(r,p,l,e))
        \/ Authorize \/ (\E o \in 1..2: Claim(o,"admitting") \/ Claim(o,"refused") \/ Deliver(o))
        \/ Replay \/ Expire \/ Edit \/ Crash \/ Restart
AtMostOnceSessionDelivery == \A o \in 1..2: delivery_count[o] <= 1
SingleWinnerPerRevision == \A r \in 0..1: winners[r] <= 1
NoUnknownNewOrigin == uncertain # 0 => revision = uncertain /\ delivery_state = "unknown"
NoExpiredOrUnauthorizedAccept == ~violation
RevivedOnlyIfUndelivered == delivery_state = "idle" /\ revision > 0 =>
    ledger[revision] = "refused" /\ delivery_count[revision] = 0
NoLateDeliveryAfterRefusal == \A o \in revived: ledger[o] = "refused" /\ delivery_count[o] = 0
OneShotDelivery == OneShot => delivery_count[1] + delivery_count[2] <= 1
RestartPreservesActiveCard == ~running => saved = card
=============================================================================
