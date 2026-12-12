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
    /\ ~stable /\ phase # "sending" /\ binding' = ~binding
    /\ UNCHANGED <<phase, stage, receipts, posts, stable, history, boundary, invalid>>

ScanFailure ==
    /\ ~stable /\ phase = "down" /\ phase' = "scanFailed"
    /\ UNCHANGED <<stage, receipts, posts, stable, binding, history, boundary, invalid>>

Discover ==
    /\ phase \in {"down", "scanFailed"} /\ phase' = IF stage = "Complete" THEN "idle" ELSE "replay"
    /\ UNCHANGED <<stage, receipts, posts, stable, binding, history, boundary, invalid>>

ReadFloor ==
    /\ phase = "replay" /\ stage = "Prepared" /\ phase' = "waitOwner"
    /\ UNCHANGED <<stage, receipts, posts, stable, binding, history, boundary, invalid>>

HandOff ==
    /\ phase = "waitOwner" /\ binding
    /\ phase' = "sending" /\ stage' = "HandedOff"
    /\ boundary' = receipts + 1
    /\ UNCHANGED <<receipts, posts, stable, binding, history, invalid>>

Send ==
    /\ phase = "sending" /\ phase' = "replay"
    /\ history' \in {"none", "multiple", "unreadable", "exact"}
    /\ invalid' = (invalid \/ ~binding \/ (receipts + 1 \in posts))
    /\ posts' = posts \union {receipts + 1}
    /\ UNCHANGED <<stage, receipts, stable, binding, boundary>>

ObserveExact ==
    /\ phase = "replay" /\ stage = "HandedOff" /\ history # "exact"
    /\ receipts + 1 \in posts /\ history' = "exact"
    /\ UNCHANGED <<phase, stage, receipts, posts, stable, binding, boundary, invalid>>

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

Next == Crash \/ Stabilize \/ Transfer \/ ScanFailure \/ Discover \/ ReadFloor
    \/ HandOff \/ Send \/ ObserveExact \/ Confirm \/ Complete

Spec == Init /\ [][Next]_vars
    /\ WF_vars(Stabilize) /\ WF_vars(Discover) /\ WF_vars(ReadFloor)
    /\ WF_vars(HandOff) /\ WF_vars(Send) /\ WF_vars(Confirm) /\ WF_vars(Complete)

OwnerAndSinglePost == ~invalid
EachAttemptAnchored == stage = "HandedOff" => boundary = receipts + 1
ReceiptsBeforeComplete == stage \in {"Queue", "Complete"} => receipts = 3 /\ posts = {1,2,3}
PreflightIsRetryable == phase = "waitOwner" => stage = "Prepared" /\ boundary = 0
Held == phase = "replay" /\ stage = "HandedOff" /\ history # "exact"
ScanRecovers == phase \in {"down", "scanFailed"} ~> phase \in {"idle", "replay"}
CrashBeforeSend == Held /\ receipts + 1 \notin posts
NoUnprovenRetry == [](CrashBeforeSend => [](stage = "HandedOff" /\ receipts + 1 \notin posts))
VisibleReplayCompletes == (<>[](~Held)) => <>(stage = "Complete")
=============================================================================
