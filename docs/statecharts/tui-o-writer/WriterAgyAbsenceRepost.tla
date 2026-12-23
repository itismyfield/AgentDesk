----------------------- MODULE WriterAgyAbsenceRepost -----------------------
EXTENDS Naturals

CONSTANTS Fix, Mut

VARIABLES attempt, wire, remote, twin, readable, passes, spent, unproven,
          reposts, restarts, follower

vars == <<attempt, wire, remote, twin, readable, passes, spent, unproven,
          reposts, restarts, follower>>

Init ==
    /\ attempt = "prepared" /\ wire = 0 /\ remote = 0
    /\ twin \in BOOLEAN /\ readable \in BOOLEAN
    /\ passes = 0 /\ spent = FALSE /\ unproven = FALSE
    /\ reposts = 0 /\ restarts = 0 /\ follower = FALSE

Visible == remote + (IF twin THEN 2 ELSE 0)

Post ==
    /\ attempt = "prepared"
    /\ attempt' = "handedOff" /\ wire' = wire + 1
    /\ UNCHANGED <<remote, twin, readable, passes, spent, unproven, reposts, restarts, follower>>

Land ==
    /\ wire > 0
    /\ wire' = wire - 1 /\ remote' = remote + 1
    /\ UNCHANGED <<attempt, twin, readable, passes, spent, unproven, reposts, restarts, follower>>

Lose ==
    /\ wire > 0
    /\ wire' = wire - 1
    /\ UNCHANGED <<attempt, remote, twin, readable, passes, spent, unproven, reposts, restarts, follower>>

Confirm ==
    /\ attempt = "handedOff" /\ readable /\ Visible = 1
    /\ attempt' = "settled" /\ passes' = 0
    /\ UNCHANGED <<wire, remote, twin, readable, spent, unproven, reposts, restarts, follower>>

CleanPass ==
    /\ Fix /\ attempt = "handedOff" /\ ~spent /\ passes < 2
    /\ wire = 0 \/ Mut = "early"
    /\ readable \/ Mut = "unreadable"
    /\ Visible = 0 \/ Mut = "ambiguous" \/ ~readable
    /\ passes' = passes + 1
    /\ UNCHANGED <<attempt, wire, remote, twin, readable, spent, unproven, reposts, restarts, follower>>

Repost ==
    /\ attempt = "handedOff" /\ passes = 2 /\ ~spent
    /\ attempt' = "prepared" /\ passes' = 0 /\ spent' = TRUE
    /\ reposts' = reposts + 1
    /\ unproven' = (unproven \/ ~(readable /\ Visible = 0 /\ wire = 0))
    /\ UNCHANGED <<wire, remote, twin, readable, restarts, follower>>

Restart ==
    /\ restarts = 0 /\ attempt = "handedOff"
    /\ restarts' = 1 /\ passes' = 0 /\ spent' = FALSE
    /\ UNCHANGED <<attempt, wire, remote, twin, readable, unproven, reposts, follower>>

Follow ==
    /\ attempt = "settled" /\ ~follower
    /\ follower' = TRUE
    /\ UNCHANGED <<attempt, wire, remote, twin, readable, passes, spent, unproven, reposts, restarts>>

Rest == UNCHANGED vars

Next == Post \/ Land \/ Lose \/ Confirm \/ CleanPass \/ Repost \/ Restart \/ Follow \/ Rest

Spec == Init /\ [][Next]_vars
    /\ WF_vars(Post) /\ WF_vars(Land \/ Lose) /\ WF_vars(Confirm)
    /\ WF_vars(CleanPass) /\ WF_vars(Repost) /\ WF_vars(Follow)

NoDuplicate == remote <= 1
RepostNeedsProof == ~unproven
OncePerProcess == reposts <= restarts + 1
HoldsWithoutEvidence == (twin \/ ~readable) => reposts = 0

FirstLossRecovers ==
    [](attempt = "handedOff" /\ wire = 0 /\ remote = 0 /\ reposts = 0
         /\ readable /\ ~twin
       => <>(attempt = "settled" \/ reposts > 0))
FollowerPosts == [](attempt = "settled" => <>follower)
=============================================================================
