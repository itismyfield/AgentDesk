------------------------- MODULE InputDriveLifecycle -------------------------
EXTENDS Naturals, FiniteSets, Sequences

CONSTANT ReleaseWake
VARIABLE lane

Initial ==
    [actor |-> 1, pending |-> FALSE, adopted |-> TRUE, retired |-> FALSE,
     runner |-> 0, closing |-> FALSE, timer |-> 0, requested |-> 0, stale |-> 0,
     observed |-> "none", ended |-> TRUE,
     host |-> FALSE, route |-> FALSE, cancelled |-> FALSE, owner |-> FALSE,
     offered |-> 0, delivered |-> 0, sent |-> {}, last |-> <<0, 0>>,
     lastReady |-> TRUE, lastOwner |-> FALSE, lastDispatchOwner |-> FALSE,
     rebooted |-> FALSE, wakes |-> 2, custody |-> "none",
     lease |-> 0, reservedOnce |-> FALSE]

Init == lane = Initial

Ready == ~lane.host /\ ~lane.route /\ lane.custody # "marker"

Offer ==
    /\ ~lane.pending /\ lane.offered < 2 /\ lane.adopted /\ ~lane.retired
    /\ lane' = [lane EXCEPT !.pending = TRUE, !.requested = lane.actor,
                 !.host = TRUE, !.route = TRUE, !.cancelled = FALSE, !.ended = FALSE,
                 !.offered = @ + 1, !.custody = "queue", !.reservedOnce = FALSE]

Reserve ==
    /\ lane.pending /\ lane.custody = "queue" /\ ~lane.reservedOnce /\ lane.adopted
    /\ lane' = [lane EXCEPT !.custody = "marker", !.lease = lane.actor, !.reservedOnce = TRUE]

Restart ==
    /\ ~lane.rebooted /\ lane.pending /\ lane.actor < 2
    /\ lane' = [lane EXCEPT !.rebooted = TRUE, !.actor = @ + 1,
                 !.adopted = FALSE, !.timer = 0, !.stale = lane.runner, !.requested = 0, !.lease = 0]

Adopt ==
    /\ ~lane.adopted
    /\ lane' = [lane EXCEPT !.adopted = TRUE,
                 !.requested = IF lane.pending THEN lane.actor ELSE 0,
                 !.custody = IF lane.custody = "marker" THEN "queue" ELSE @]

TakeOwner ==
    /\ lane.pending /\ lane.adopted /\ ~lane.retired /\ ~lane.owner
    /\ lane' = [lane EXCEPT !.owner = TRUE, !.requested = lane.actor, !.timer = 0]

Start ==
    /\ lane.runner = 0 /\ lane.requested = lane.actor
    /\ lane.pending /\ lane.adopted /\ ~lane.retired
    /\ lane' = [lane EXCEPT !.runner = lane.actor, !.closing = FALSE, !.observed = "none"]

Defer ==
    /\ lane.wakes > 0 /\ lane.pending /\ lane.adopted /\ ~lane.retired
    /\ lane.runner = lane.actor /\ ~lane.closing /\ lane.timer = 0
    /\ lane' = [lane EXCEPT !.timer = lane.runner, !.wakes = @ - 1]

Wake ==
    /\ lane.wakes > 0 /\ lane.pending /\ lane.adopted /\ ~lane.retired
    /\ lane' = [lane EXCEPT !.requested = lane.actor, !.timer = 0, !.wakes = @ - 1]

CancelRequest ==
    /\ lane.pending /\ lane.host /\ ~lane.cancelled
    /\ lane' = [lane EXCEPT !.cancelled = TRUE]

HostClears ==
    /\ lane.pending /\ lane.host
    /\ lane' = [lane EXCEPT !.host = FALSE, !.ended = TRUE,
                 !.requested = IF ReleaseWake /\ ~lane.route /\ lane.custody # "marker" /\ lane.adopted
                               THEN lane.actor ELSE @]

RouteClears ==
    /\ lane.pending /\ lane.route
    /\ lane' = [lane EXCEPT !.route = FALSE,
                 !.requested = IF ReleaseWake /\ ~lane.host /\ lane.custody # "marker" /\ lane.adopted
                               THEN lane.actor ELSE @]

LeaseClears ==
    /\ lane.pending /\ lane.custody = "marker" /\ lane.lease = lane.actor /\ lane.adopted
    /\ lane' = [lane EXCEPT !.custody = "queue", !.lease = 0,
                 !.requested = IF ReleaseWake /\ ~lane.host /\ ~lane.route
                               THEN lane.actor ELSE @]

Timer ==
    /\ lane.timer = lane.actor
    /\ lane' = [lane EXCEPT !.timer = 0, !.requested = lane.actor]

Observe ==
    /\ lane.runner = lane.actor /\ ~lane.closing
    /\ lane.requested = lane.actor /\ lane.pending /\ lane.adopted /\ ~lane.retired
    /\ lane.observed = "none"
    /\ lane' = [lane EXCEPT !.observed = IF lane.owner THEN "owner" ELSE "local"]

OwnerRecheck ==
    /\ lane.runner = lane.actor /\ ~lane.closing /\ lane.pending
    /\ lane.requested = lane.actor /\ lane.adopted /\ lane.owner /\ lane.observed = "local"
    /\ lane' = [lane EXCEPT !.observed = "owner"]

Look ==
    /\ lane.runner = lane.actor /\ ~lane.closing
    /\ lane.requested = lane.actor /\ lane.pending /\ lane.adopted /\ ~lane.retired
    /\ lane.observed = (IF lane.owner THEN "owner" ELSE "local")
    /\ lane' = IF Ready
               THEN [lane EXCEPT !.pending = FALSE, !.requested = 0, !.timer = 0,
                     !.custody = "none", !.lease = 0, !.delivered = @ + 1, !.sent = @ \cup {lane.offered},
                     !.last = <<lane.runner, lane.actor>>, !.observed = "none",
                     !.lastReady = Ready, !.lastOwner = lane.owner, !.lastDispatchOwner = (lane.observed = "owner")]
               ELSE [lane EXCEPT !.requested = 0, !.observed = "none"]

Clear ==
    /\ lane.pending
    /\ lane' = [lane EXCEPT !.pending = FALSE, !.timer = 0, !.requested = 0, !.custody = "none", !.lease = 0, !.observed = "none"]

Retire ==
    /\ ~lane.pending /\ ~lane.retired /\ lane.adopted /\ lane.actor < 2
    /\ lane' = [lane EXCEPT !.retired = TRUE, !.timer = 0, !.stale = lane.runner]

Successor ==
    /\ lane.retired /\ lane.offered < 2
    /\ lane' = [lane EXCEPT !.actor = @ + 1, !.retired = FALSE,
                 !.adopted = TRUE, !.pending = TRUE, !.host = TRUE, !.route = TRUE,
                 !.owner = FALSE, !.cancelled = FALSE, !.ended = FALSE, !.offered = @ + 1,
                 !.custody = "queue", !.reservedOnce = FALSE, !.requested = lane.actor + 1]

BeginExit ==
    /\ lane.runner # 0 /\ ~lane.closing
    /\ (~lane.pending \/ lane.retired \/ lane.runner # lane.actor
        \/ (lane.requested = 0 /\ lane.timer = 0))
    /\ lane' = [lane EXCEPT !.closing = TRUE]

Exit ==
    /\ lane.runner # 0 /\ lane.closing
    /\ lane' = IF lane.pending /\ lane.runner = lane.actor /\ lane.requested # 0
               THEN [lane EXCEPT !.closing = FALSE]
               ELSE [lane EXCEPT !.runner = 0, !.closing = FALSE, !.timer = 0, !.observed = "none"]

Late ==
    /\ lane.stale # 0
    /\ lane' = [lane EXCEPT !.stale = 0]

NoTimerWithoutLiveWork == lane.timer # 0 =>
    (lane.pending /\ ~lane.retired /\ lane.runner = lane.actor /\ lane.timer = lane.runner)
NoForeignEffect == lane.last[1] = lane.last[2]
NoForeignRequest == lane.requested \in {0, lane.actor}
NoDoubleStart == lane.delivered = Cardinality(lane.sent)
CustodyPreserved == lane.pending <=> lane.custody \in {"queue", "marker"}
NoForeignLease == lane.lease # 0 =>
    (lane.pending /\ lane.custody = "marker" /\ lane.lease = lane.actor /\ lane.adopted)
NoStartWhileHeld == lane.lastReady /\ (lane.pending => lane.offered \notin lane.sent)
NoCancelledLiveRelease == (lane.pending /\ lane.cancelled /\ ~lane.ended) => lane.host
NoForeignOwnerDispatch == lane.lastOwner = lane.lastDispatchOwner
EmptyEventuallyStops == (~lane.pending) ~> (lane.runner = 0 \/ lane.pending)
ReadyEventuallyJudged ==
    (lane.pending /\ Ready /\ lane.adopted) ~> (~lane.pending \/ ~Ready)

Next == Offer \/ Reserve \/ Restart \/ Adopt \/ TakeOwner \/ Start \/ Defer \/ Wake
        \/ CancelRequest \/ HostClears \/ RouteClears \/ LeaseClears \/ Timer \/ Observe \/ OwnerRecheck \/ Look \/ Clear
        \/ Retire \/ Successor \/ BeginExit \/ Exit \/ Late
Spec == Init /\ [][Next]_lane /\ WF_lane(Adopt) /\ WF_lane(Start)
        /\ WF_lane(Timer) /\ WF_lane(Observe) /\ WF_lane(OwnerRecheck) /\ WF_lane(Look) /\ WF_lane(BeginExit) /\ WF_lane(Exit)
=============================================================================
