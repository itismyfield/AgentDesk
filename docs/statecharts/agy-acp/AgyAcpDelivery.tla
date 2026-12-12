--------------------------- MODULE AgyAcpDelivery ---------------------------
EXTENDS Naturals

VARIABLES phase, stage, receipts, posts, stable, binding, history, boundary, invalid
vars == <<phase, stage, receipts, posts, stable, binding, history, boundary, invalid>>

Init ==
    /\ phase = "down" /\ stage = "Prepared" /\ receipts = 0 /\ posts = {}
    /\ stable = FALSE /\ binding \in BOOLEAN /\ history = "none"
    /\ boundary = 0 /\ invalid = FALSE

Crash ==
    /\ ~stable /\ phase # "down" /\ phase' = "down"
    /\ UNCHANGED <<stage, receipts, posts, stable, binding, history, boundary, invalid>>

Stabilize ==
    /\ ~stable /\ stable' = TRUE /\ binding' = TRUE
    /\ UNCHANGED <<phase, stage, receipts, posts, history, boundary, invalid>>

Transfer ==
    /\ ~stable /\ binding' = ~binding
    /\ UNCHANGED <<phase, stage, receipts, posts, stable, history, boundary, invalid>>

Discover ==
    /\ phase = "down" /\ phase' = IF stage = "Complete" THEN "idle" ELSE "replay"
    /\ UNCHANGED <<stage, receipts, posts, stable, binding, history, boundary, invalid>>

ReadFloor ==
    /\ phase = "replay" /\ stage = "Prepared" /\ phase' = "waitOwner"
    /\ UNCHANGED <<stage, receipts, posts, stable, binding, history, boundary, invalid>>

HandOff ==
    /\ phase = "waitOwner" /\ binding
    /\ phase' = "replay" /\ stage' = "HandedOff"
    /\ boundary' = receipts + 1
    /\ history' \in {"none", "multiple", "unreadable", "exact"}
    /\ invalid' = (invalid \/ ~binding \/ (receipts + 1 \in posts))
    /\ posts' = posts \union {receipts + 1}
    /\ UNCHANGED <<receipts, stable, binding>>

Confirm ==
    /\ phase = "replay" /\ stage = "HandedOff" /\ history = "exact"
    /\ receipts' = receipts + 1
    /\ stage' = IF receipts' = 3 THEN "Queue" ELSE "Prepared"
    /\ history' = "none" /\ boundary' = 0
    /\ UNCHANGED <<phase, posts, stable, binding, invalid>>

Complete ==
    /\ phase = "replay" /\ stage = "Queue" /\ binding
    /\ phase' = "idle" /\ stage' = "Complete"
    /\ UNCHANGED <<receipts, posts, stable, binding, history, boundary, invalid>>

Next == Crash \/ Stabilize \/ Transfer \/ Discover \/ ReadFloor \/ HandOff \/ Confirm \/ Complete

Spec == Init /\ [][Next]_vars
    /\ WF_vars(Stabilize) /\ WF_vars(Discover) /\ WF_vars(ReadFloor)
    /\ WF_vars(HandOff) /\ WF_vars(Confirm) /\ WF_vars(Complete)

OwnerAndSinglePost == ~invalid
EachAttemptAnchored == stage = "HandedOff" => boundary = receipts + 1
ReceiptsBeforeComplete == stage \in {"Queue", "Complete"} => receipts = 3 /\ posts = {1,2,3}
PreflightIsRetryable == phase = "waitOwner" => stage = "Prepared" /\ boundary = 0
Held == phase = "replay" /\ stage = "HandedOff" /\ history # "exact"
RowlessReplay == stable ~> (stage = "Complete" \/ Held)
=============================================================================
