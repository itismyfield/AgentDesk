------------------------- MODULE InputDriveLifecycle -------------------------
EXTENDS Naturals

CONSTANT Backoff
VARIABLE lane

Initial ==
    [actor |-> 1, pending |-> FALSE, adopted |-> TRUE, retired |-> FALSE,
     runner |-> 0, timer |-> 0, requested |-> 0, stale |-> 0,
     ready |-> FALSE, delivered |-> 0, last |-> <<0, 0>>, rebooted |-> FALSE,
     hints |-> 2]

Init == lane = Initial

Offer ==
    /\ ~lane.pending /\ lane.delivered < 2 /\ lane.adopted /\ ~lane.retired
    /\ lane' = [lane EXCEPT !.pending = TRUE, !.requested = lane.actor, !.ready = FALSE]

Restart ==
    /\ ~lane.rebooted /\ lane.pending /\ lane.actor < 2
    /\ lane' = [lane EXCEPT !.rebooted = TRUE, !.actor = @ + 1,
                 !.adopted = FALSE, !.timer = 0, !.stale = lane.runner, !.runner = 0,
                 !.requested = 0]

Adopt ==
    /\ ~lane.adopted
    /\ lane' = [lane EXCEPT !.adopted = TRUE,
                 !.requested = IF lane.pending THEN lane.actor ELSE 0]

Start ==
    /\ lane.runner = 0 /\ lane.requested = lane.actor
    /\ lane.pending /\ lane.adopted /\ ~lane.retired
    /\ lane' = [lane EXCEPT !.runner = lane.actor]

Wake ==
    /\ lane.hints > 0 /\ lane.pending /\ lane.adopted /\ ~lane.retired
    /\ lane' = [lane EXCEPT !.requested = lane.actor, !.timer = 0, !.hints = @ - 1]

Rearm ==
    /\ Backoff /\ lane.runner = lane.actor /\ lane.pending /\ ~lane.retired
    /\ lane.timer = 0 /\ lane.requested = 0
    /\ lane' = [lane EXCEPT !.timer = lane.runner]

HostClears ==
    /\ lane.pending /\ ~lane.ready
    /\ lane' = [lane EXCEPT !.ready = TRUE]

Timer ==
    /\ lane.timer = lane.actor
    /\ lane' = [lane EXCEPT !.timer = 0, !.requested = lane.actor]

Look ==
    /\ lane.runner = lane.actor /\ lane.requested = lane.actor /\ lane.pending
    /\ lane' = IF lane.ready
               THEN [lane EXCEPT !.pending = FALSE, !.requested = 0,
                    !.delivered = @ + 1, !.last = <<lane.runner, lane.actor>>]
               ELSE [lane EXCEPT !.requested = 0]

Clear ==
    /\ lane.pending
    /\ lane' = [lane EXCEPT !.pending = FALSE, !.timer = 0, !.requested = 0]

Retire ==
    /\ ~lane.pending /\ ~lane.retired /\ lane.adopted /\ lane.actor < 2
    /\ lane' = [lane EXCEPT !.retired = TRUE, !.timer = 0, !.stale = lane.runner]

Successor ==
    /\ lane.retired
    /\ lane' = [lane EXCEPT !.actor = @ + 1, !.retired = FALSE,
                 !.adopted = TRUE, !.pending = TRUE, !.ready = FALSE,
                 !.requested = lane.actor + 1]

Exit ==
    /\ lane.runner # 0
    /\ (~lane.pending \/ lane.retired \/ lane.runner # lane.actor)
    /\ lane' = [lane EXCEPT !.runner = 0, !.timer = 0]

Late ==
    /\ lane.stale # 0
    /\ lane' = [lane EXCEPT !.stale = 0,
                 !.requested = IF lane.stale = lane.actor /\ lane.pending /\ ~lane.retired
                               THEN lane.stale ELSE @]

NoTimerWithoutLiveWork == lane.timer # 0 =>
    (lane.pending /\ ~lane.retired /\ lane.runner = lane.actor /\ lane.timer = lane.runner)
NoForeignEffect == lane.last[1] = lane.last[2]
NoForeignRequest == lane.requested \in {0, lane.actor}
EmptyEventuallyStops == (~lane.pending) ~> (lane.runner = 0 \/ lane.pending)
ReadyEventuallyJudged ==
    (lane.pending /\ lane.ready /\ lane.adopted) ~> (~lane.pending \/ ~lane.ready)

Next == Offer \/ Restart \/ Adopt \/ Start \/ Wake \/ Rearm \/ HostClears \/ Timer \/ Look \/ Clear
        \/ Retire \/ Successor \/ Exit \/ Late
Spec == Init /\ [][Next]_lane /\ WF_lane(Adopt) /\ WF_lane(Start) /\ WF_lane(Rearm)
        /\ WF_lane(Timer) /\ WF_lane(Look) /\ WF_lane(Exit)
=============================================================================
