------------------------- MODULE ProjectLane -------------------------
EXTENDS Naturals, FiniteSets
CONSTANT Mutation
VARIABLE lane
vars == <<lane>>
Accounts == {1, 2}
Terminal == {"Fallback", "Passed", "Failed", "Errored", "Cancelled"}

Init == lane = [phase |-> "Reserved", seat |-> FALSE, live |-> 0,
                session |-> 0, node |-> 0, account |-> 0, blocked |-> {},
                turns |-> 0, asks |-> 0, quotaFailures |-> 0,
                cancel |-> FALSE, cancelProof |-> FALSE]

Acquire ==
    /\ lane.phase \in {"Reserved", "Deferred"}
    /\ lane' = [lane EXCEPT !.phase = "Ready", !.seat = TRUE, !.node = 1]

NoAccount ==
    /\ lane.phase = "Ready"
    /\ lane' = [lane EXCEPT !.phase = IF lane.session = 0 THEN "Fallback" ELSE "Deferred",
                 !.seat = FALSE]

Launch(account) ==
    /\ lane.phase = "Ready" /\ lane.live = 0 /\ lane.turns < 3
    /\ account \in Accounts \ lane.blocked
    /\ lane' = [lane EXCEPT !.phase = "Running", !.live = 1, !.session = 1,
                 !.account = account, !.turns = @ + 1]

RepeatPoll ==
    /\ lane.phase = "Running"
    /\ IF Mutation = "duplicate" THEN lane' = [lane EXCEPT !.live = 2]
       ELSE UNCHANGED vars

LostContact ==
    /\ lane.phase \in {"Running", "Stopping"}
    /\ lane' = [lane EXCEPT !.phase = "Unknown"]

RecoverContact ==
    /\ lane.phase = "Unknown"
    /\ IF Mutation = "unknown-relaunch"
       THEN lane' = [lane EXCEPT !.node = 2, !.live = 2]
       ELSE lane' = [lane EXCEPT !.phase = IF lane.cancel THEN "Stopping" ELSE "Running"]

QuotaExit ==
    /\ lane.phase = "Running"
    /\ lane' = [lane EXCEPT !.phase = IF Mutation = "quota-failure" THEN "Failed" ELSE "Ready",
                 !.seat = Mutation # "quota-failure", !.live = 0,
                 !.blocked = @ \cup {lane.account},
                 !.quotaFailures = IF Mutation = "quota-failure" THEN @ + 1 ELSE @]

QuotaReset ==
    /\ lane.phase = "Deferred" /\ lane.blocked # {}
    /\ lane' = [lane EXCEPT !.blocked = {}]

ProcessExit ==
    /\ lane.phase = "Running"
    /\ lane' = [lane EXCEPT !.phase = "Review", !.live = 0]

Orphan ==
    /\ lane.phase = "Running"
    /\ lane' = [lane EXCEPT !.phase = "Errored", !.seat = FALSE, !.live = 0]

ValidReport ==
    /\ lane.phase = "Review"
    /\ lane' = [lane EXCEPT !.phase = "Passed", !.seat = FALSE]

InvalidReport ==
    /\ lane.phase = "Review"
    /\ IF lane.asks = 0 THEN lane' = [lane EXCEPT !.phase = "Ready", !.asks = 1]
       ELSE lane' = [lane EXCEPT !.phase = "Errored", !.seat = FALSE]

Cancel ==
    /\ lane.phase \notin Terminal \cup {"Stopping"} /\ ~lane.cancel
    /\ IF lane.live = 0 THEN
          lane' = [lane EXCEPT !.phase = "Cancelled", !.cancel = TRUE,
                   !.seat = FALSE, !.cancelProof = TRUE]
       ELSE IF Mutation = "early-cancel" THEN
          lane' = [lane EXCEPT !.phase = "Cancelled", !.cancel = TRUE, !.seat = FALSE]
       ELSE lane' = [lane EXCEPT !.cancel = TRUE,
                     !.phase = IF lane.phase = "Unknown" THEN "Unknown" ELSE "Stopping"]

StopExit ==
    /\ lane.phase = "Stopping"
    /\ lane' = [lane EXCEPT !.phase = "Cancelled", !.seat = FALSE,
                 !.live = 0, !.cancelProof = TRUE]

Wait ==
    /\ lane.phase \in {"Deferred", "Unknown", "Stopping", "Ready"}
    /\ UNCHANGED vars

Done == lane.phase \in Terminal /\ UNCHANGED vars

Next == Acquire \/ NoAccount \/ (\E account \in Accounts : Launch(account))
    \/ RepeatPoll \/ LostContact \/ RecoverContact \/ QuotaExit \/ QuotaReset
    \/ ProcessExit \/ Orphan \/ ValidReport \/ InvalidReport \/ Cancel \/ StopExit \/ Wait \/ Done

OneLiveProcess == lane.live <= 1
LiveOwnerHasSeat == lane.live > 0 => lane.seat /\ lane.session = 1 /\ lane.node = 1
UnknownKeepsOwner == lane.phase = "Unknown" => lane.live = 1 /\ lane.seat /\ lane.node = 1 /\ lane.session = 1
FallbackNoSession == lane.phase = "Fallback" => lane.session = 0 /\ lane.turns = 0 /\ ~lane.seat /\ lane.live = 0
DeferredSameSession == lane.phase = "Deferred" => lane.session = 1 /\ lane.turns > 0 /\ ~lane.seat /\ lane.live = 0
QuotaDoesNotCountFailure == lane.quotaFailures = 0
AskAtMostOnce == lane.asks <= 1
NoLaunchAfterCancel == lane.cancel => lane.phase \in {"Stopping", "Unknown", "Cancelled"}
CancelNeedsProof == lane.phase = "Cancelled" => lane.cancelProof /\ lane.live = 0
TerminalReleasesSeat == lane.phase \in Terminal => ~lane.seat /\ lane.live = 0
GateItems == {1, 2}
GateConditions == {"after", "item_released", "deployment", "decision", "human"}
GateInit == \E overlap \in BOOLEAN :
    lane = [overlap |-> overlap, held |-> [i \in GateItems |-> "none"],
            ready |-> [i \in GateItems |-> FALSE],
            open |-> [i \in GateItems |-> FALSE]]

GateHold(i, condition) ==
    /\ ~lane.open[i] /\ lane.held[i] = "none"
    /\ lane' = [lane EXCEPT !.held[i] = condition, !.ready[i] = FALSE]

GateProof(i) ==
    /\ lane.held[i] \in GateConditions \ {"human"} /\ ~lane.ready[i]
    /\ lane' = [lane EXCEPT !.ready[i] = TRUE]

GateRelease(i) ==
    /\ lane.held[i] # "none" /\ lane.ready[i]
    /\ lane' = [lane EXCEPT !.held[i] = "none", !.ready[i] = FALSE]

GateManualClear(i) ==
    /\ lane.held[i] # "none"
    /\ lane' = [lane EXCEPT !.held[i] = "none", !.ready[i] = FALSE]

GateReserve(i) ==
    /\ ~lane.open[i] /\ (Mutation = "planner-no-hold" \/ lane.held[i] = "none")
    /\ (Mutation = "planner-no-exclusion" \/ ~lane.overlap \/ ~lane.open[3-i])
    /\ lane' = [lane EXCEPT !.open[i] = TRUE]

GateSettle(i) ==
    /\ lane.open[i]
    /\ lane' = [lane EXCEPT !.open[i] = FALSE]

GateNext == \E i \in GateItems :
    (\E condition \in GateConditions : GateHold(i, condition))
    \/ GateProof(i) \/ GateRelease(i) \/ GateManualClear(i)
    \/ GateReserve(i) \/ GateSettle(i)

GateOneWriter == lane.overlap => ~(lane.open[1] /\ lane.open[2])
GateNoWorkDuringHold == \A i \in GateItems : lane.held[i] # "none" => ~lane.open[i]
=======================================================================
