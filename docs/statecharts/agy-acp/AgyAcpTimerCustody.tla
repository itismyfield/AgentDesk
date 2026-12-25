------------------------- MODULE AgyAcpTimerCustody -------------------------
EXTENDS Naturals, FiniteSets
CONSTANT Fault
VARIABLE s
vars == <<s>>

Init ==
    s = [turn |-> 1, phase |-> "working", step |-> "body", ready |-> FALSE,
           sampled |-> FALSE, invalidPark |-> FALSE, steered |-> FALSE, owed |-> {"F"}, inherited |-> {},
           wake |-> "none", parent |-> "written", follow |-> "absent", row |-> "idle",
           locked |-> FALSE, crashed |-> FALSE, flushed |-> FALSE, lost |-> FALSE,
           waiting |-> FALSE, mailbox |-> "unclaimed", timer |-> TRUE, failure |-> FALSE, boundary |-> FALSE]

Usage ==
    /\ s.phase = "working" /\ s.step \in {"body","fresh-body"}
    /\ s' = [s EXCEPT !.step = IF s.step = "body" THEN "usage" ELSE "fresh-usage",
                      !.ready = TRUE]

Steer ==
    /\ s.phase = "working" /\ ~s.steered
    /\ s' = [s EXCEPT !.steered = TRUE, !.sampled = FALSE, !.owed = @ \cup {"S"}]

EarlierReply ==
    /\ s.phase = "working" /\ Cardinality(s.owed) > 1
    /\ \E id \in s.owed: s' = [s EXCEPT !.sampled = FALSE, !.owed = @ \ {id}]

NewSchedule ==
    /\ s.phase = "working" /\ ~s.timer
    /\ s' = [s EXCEPT !.timer = TRUE, !.step = "new-call", !.ready = FALSE, !.sampled = FALSE]

LateCall ==
    /\ s.phase = "working" /\ s.step = "usage"
    /\ s' = [s EXCEPT !.step = "new-call", !.sampled = FALSE, !.ready = Fault = "stale-usage"]

FreshBody ==
    /\ s.phase = "working" /\ s.step = "new-call"
    /\ s' = [s EXCEPT !.step = "fresh-body", !.ready = FALSE, !.sampled = FALSE]

Quiet ==
    /\ s.phase = "working" /\ s.timer /\ s.ready /\ ~s.sampled
    /\ s' = [s EXCEPT !.sampled = TRUE]

Park ==
    /\ s.phase = "working" /\ s.timer /\ s.sampled /\ s.ready /\ Fault # "before"
    /\ s' = [s EXCEPT !.phase = "parked", !.invalidPark = s.step \notin {"usage","fresh-usage"},
              !.parent = "sealed", !.inherited = IF Fault = "only-f" THEN {"F"} ELSE s.owed]

PublishParent ==
    /\ s.parent = "sealed"
    /\ s' = [s EXCEPT !.parent = "published"]

Wake ==
    /\ s.phase = "parked" /\ s.wake = "none"
    /\ \E payload \in {"body","activity-only"}:
        s' = [s EXCEPT !.wake = payload, !.timer = FALSE]

Reply ==
    /\ s.wake # "none" /\ s.owed # {}
    /\ \E id \in s.owed:
        s' = [s EXCEPT !.owed = @ \ {id}, !.inherited = @ \ {id}]

Due == s.wake # "none" /\ ~s.flushed

Lock ==
    /\ Due /\ (s.parent = "published" \/ Fault = "ignore-older")
    /\ (s.mailbox # "claimed" \/ Fault = "stale-mailbox") /\ s.follow = "absent" /\ ~s.locked
    /\ s' = [s EXCEPT !.locked = TRUE]

Claim ==
    /\ s.locked /\ s.follow = "absent" /\ s.row = "idle"
    /\ s' = [s EXCEPT !.row = "same-nonce"]

Reserve ==
    /\ s.locked /\ s.follow = "absent" /\ s.row = "same-nonce"
    /\ ~(Fault = "reject-same-nonce" /\ s.crashed)
    /\ s' = [s EXCEPT !.follow = "reserved", !.locked = FALSE]

Crash ==
    /\ s.locked /\ s.row = "same-nonce" /\ ~s.crashed
    /\ s' = [s EXCEPT !.locked = FALSE, !.crashed = TRUE]

LaterBoundary ==
    /\ s.follow = "reserved" /\ s.owed # {}
    /\ s.wake = "body" /\ ~s.boundary
    /\ s' = [s EXCEPT !.boundary = TRUE]

Settle ==
    /\ s.follow = "reserved" /\ (s.inherited = {} \/ s.boundary)
    /\ s' = [s EXCEPT !.follow = "settled", !.row = "idle", !.flushed = TRUE,
              !.failure = s.wake = "activity-only" /\ Fault = "empty-failure"]

Queue ==
    /\ s.turn < 3 /\ ~s.waiting
    /\ s' = [s EXCEPT !.waiting = TRUE]

ClaimInput ==
    /\ s.waiting /\ s.phase = "parked" /\ s.parent = "published" /\ s.row = "idle"
    /\ ~s.locked /\ s.follow = "absent" /\ s.mailbox = "unclaimed"
    /\ s' = [s EXCEPT !.mailbox = "claimed"]

DeferInput ==
    /\ s.mailbox = "claimed" /\ Due
    /\ s' = [s EXCEPT !.mailbox = "released"]

RestartBeforePark ==
    /\ s.phase = "working" /\ s.sampled /\ ~s.crashed
    /\ s' = [s EXCEPT !.sampled = FALSE, !.crashed = TRUE]

NextInput ==
    /\ s.waiting /\ s.turn < 3 /\ s.phase = "parked" /\ s.parent = "published"
    /\ ~s.locked /\ s.row = "idle"
    /\ ~Due \/ (Fault = "closed-skip" /\ s.owed = {})
    /\ s' = [s EXCEPT !.turn = @ + 1, !.phase = "working", !.step = "body",
               !.ready = FALSE, !.sampled = FALSE, !.steered = FALSE, !.owed = {"F"}, !.inherited = {},
               !.waiting = FALSE, !.mailbox = "unclaimed", !.lost = Due, !.wake = "none",
               !.parent = "written", !.follow = "absent", !.flushed = FALSE,
               !.boundary = FALSE, !.crashed = FALSE]

Next == ClaimInput \/ DeferInput \/ Steer \/ EarlierReply \/ Queue \/ RestartBeforePark \/ NewSchedule \/ Usage \/ LateCall \/ FreshBody \/ Quiet \/ Park \/ PublishParent \/ Wake \/ Reply
        \/ Lock \/ Claim \/ Reserve \/ Crash \/ LaterBoundary \/ Settle \/ NextInput
Spec == Init /\ [][Next]_vars /\ WF_vars(PublishParent) /\ WF_vars(Reply)
        /\ WF_vars(Usage) /\ WF_vars(FreshBody) /\ WF_vars(Quiet) /\ WF_vars(Park)
        /\ WF_vars(DeferInput) /\ WF_vars(NextInput) /\ WF_vars(Lock) /\ WF_vars(Claim) /\ WF_vars(Reserve) /\ WF_vars(Settle)
NoEarlyPark == ~s.invalidPark
OlderOutputFirst == ~s.lost
NoEmptyFailure == ~s.failure
LockedReservation == s.follow # "reserved" \/ (s.parent = "published" /\ s.row = "same-nonce")
MailboxExclusive == ~(s.locked /\ s.mailbox = "claimed")
WakeProgress == Due ~> s.flushed
ParentProgress == (s.ready /\ s.timer /\ s.phase = "working") ~> (s.parent = "published")
QueuedRuns == (s.waiting /\ s.phase = "parked") ~> (~s.waiting)
=============================================================================
