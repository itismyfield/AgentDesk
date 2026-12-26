------------------------- MODULE ProjectLane -------------------------
EXTENDS Naturals, FiniteSets
CONSTANT Mutation
VARIABLE lane
vars == <<lane>>
Accounts == {1, 2}
Terminal == {"Fallback", "Passed", "Failed", "Errored", "Cancelled"}

InitialLane(review, phase, ci) ==
    [review |-> review, changed |-> FALSE, phase |-> phase, ci |-> ci, seat |-> FALSE, live |-> 0,
     session |-> 0, node |-> 0, account |-> 0, blocked |-> {},
     turns |-> 0, asks |-> 0, quotaFailures |-> 0,
     cancel |-> FALSE, cancelProof |-> FALSE, finish |-> FALSE, turnsAtFinish |-> 0]

Init == \E review \in BOOLEAN : lane = InitialLane(review, "Reserved", [owner |-> "none"])

Refused == lane.review /\ lane.changed /\ Mutation # "accept-changed"

ChangeTarget ==
    /\ lane.phase = "Running" /\ ~lane.changed
    /\ lane' = [lane EXCEPT !.changed = TRUE]

RefuseChanged ==
    /\ lane.phase \in {"Ready", "Review"} /\ Refused
    /\ lane' = [lane EXCEPT !.phase = "Errored", !.seat = FALSE]

Acquire ==
    /\ lane.phase \in {"Reserved", "Deferred"} /\ ~lane.finish
    /\ lane' = [lane EXCEPT !.phase = "Ready", !.seat = TRUE, !.node = 1]

NoAccount ==
    /\ lane.phase = "Ready"
    /\ lane' = [lane EXCEPT !.phase = "Fallback", !.seat = FALSE]

NoSeat ==
    /\ lane.phase = "Ready"
    /\ lane' = [lane EXCEPT !.phase = IF lane.session = 0 THEN "Fallback" ELSE "Deferred",
                 !.seat = FALSE]

Launch(account) ==
    /\ lane.phase = "Ready" /\ lane.live = 0 /\ lane.turns < 3 /\ ~Refused
    /\ (~lane.finish \/ Mutation = "start-after-finish")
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
    /\ \/ lane' = [lane EXCEPT !.phase = "Errored", !.seat = FALSE, !.live = 0]
       \/ /\ lane.asks = 0 /\ ~lane.finish
          /\ lane' = [lane EXCEPT !.phase = "Ready", !.live = 0, !.asks = 1]

ValidReport ==
    /\ lane.phase = "Review" /\ ~Refused
    /\ lane' = [lane EXCEPT !.phase = "Passed", !.seat = FALSE]

InvalidReport ==
    /\ lane.phase = "Review" /\ ~Refused
    /\ IF lane.asks = 0 /\ ~lane.finish THEN lane' = [lane EXCEPT !.phase = "Ready", !.asks = 1]
       ELSE lane' = [lane EXCEPT !.phase = "Errored", !.seat = FALSE]

FinishAssigned ==
    /\ lane.phase \notin Terminal /\ ~lane.cancel /\ ~lane.finish
    /\ lane' = [lane EXCEPT !.finish = TRUE, !.turnsAtFinish = lane.turns]

FinishSettled ==
    /\ lane.finish /\ ~lane.cancel /\ lane.live = 0
    /\ lane.phase \in {"Reserved", "Ready", "Deferred"}
    /\ lane' = [lane EXCEPT !.phase = "Cancelled", !.seat = FALSE, !.cancelProof = TRUE]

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

Next == ChangeTarget \/ RefuseChanged \/ Acquire \/ NoAccount \/ NoSeat \/ (\E account \in Accounts : Launch(account))
    \/ RepeatPoll \/ LostContact \/ RecoverContact \/ QuotaExit \/ QuotaReset
    \/ ProcessExit \/ Orphan \/ ValidReport \/ InvalidReport \/ FinishAssigned \/ FinishSettled \/ Cancel \/ StopExit \/ Wait \/ Done

CiTests == {1, 2}
CiInit ==
    \E owner \in {"tool", "server"}, complete \in BOOLEAN,
       source \in {"peer", "self", "foreign", "expired"}, item \in SUBSET CiTests, main \in SUBSET CiTests :
        lane = InitialLane(FALSE, "CheckingCI",
            [owner |-> owner, complete |-> complete, source |-> source, item |-> item, main |-> main,
             toolRetries |-> 0, serverRetries |-> 0, mainRed |-> FALSE])

CiRetries == lane.ci.toolRetries + lane.ci.serverRetries
CiCovered == lane.ci.complete /\ CiTests \subseteq
    (lane.ci.main \cup (IF lane.ci.source = "peer" THEN lane.ci.item ELSE {}))

CiFail ==
    /\ lane.phase \in {"CheckingCI", "MainWait"}
    /\ \E red \in BOOLEAN : lane' = [lane EXCEPT !.phase = "CiFailed", !.ci.mainRed = red]

CiPass == lane.phase = "CheckingCI" /\ lane' = [lane EXCEPT !.phase = "CiPassed"]

CiRetry ==
    /\ lane.phase = "CiFailed" /\ CiCovered /\ CiRetries = 0
    /\ IF lane.ci.owner = "tool"
       THEN lane' = [lane EXCEPT !.phase = "CheckingCI", !.ci.toolRetries = @ + 1]
       ELSE lane' = [lane EXCEPT !.phase = "CheckingCI", !.ci.serverRetries = @ + 1]

CiWaiting == lane.ci.toolRetries = 1 /\ lane.ci.mainRed
CiMainWait ==
    /\ lane.phase = "CiFailed" /\ CiWaiting
    /\ lane' = [lane EXCEPT !.phase = "MainWait"]

CiReturn ==
    /\ lane.phase = "CiFailed" /\ ~CiWaiting /\ (~CiCovered \/ CiRetries > 0)
    /\ lane' = [lane EXCEPT !.phase = "Implement"]

CiNext == CiFail \/ CiPass \/ CiRetry \/ CiMainWait \/ CiReturn
    \/ (lane.phase \in {"Implement", "CiPassed"} /\ UNCHANGED vars)

WithCiInit == Init \/ CiInit
WithCiNext == IF lane.ci.owner # "none" THEN CiNext ELSE Next
CiOneRetry == IF lane.ci.owner # "none" THEN
    /\ CiRetries <= 1
    /\ (lane.ci.toolRetries = 1 => lane.ci.owner = "tool")
    /\ (lane.ci.serverRetries = 1 => lane.ci.owner = "server")
    /\ (lane.phase = "MainWait" => CiWaiting)
    /\ (lane.phase = "Implement" => ~CiWaiting /\ (CiCovered => CiRetries = 1))
    /\ (CiRetries > 0 => lane.ci.complete /\ \A t \in CiTests :
        t \in lane.ci.main \/ (t \in lane.ci.item /\ lane.ci.source = "peer"))
    ELSE TRUE

OneLiveProcess == lane.live <= 1
LiveOwnerHasSeat == lane.live > 0 => lane.seat /\ lane.session = 1 /\ lane.node = 1
UnknownKeepsOwner == lane.phase = "Unknown" => lane.live = 1 /\ lane.seat /\ lane.node = 1 /\ lane.session = 1
FallbackNotLive == lane.phase = "Fallback" => ~lane.seat /\ lane.live = 0
DeferredSameSession == lane.phase = "Deferred" => lane.session = 1 /\ lane.turns > 0 /\ ~lane.seat /\ lane.live = 0
PassedReviewSawOneTarget == lane.phase = "Passed" /\ lane.review => ~lane.changed
QuotaDoesNotCountFailure == lane.quotaFailures = 0
AskAtMostOnce == lane.asks <= 1
FinishStartsNothing == lane.finish => lane.turns = lane.turnsAtFinish
NoLaunchAfterCancel == lane.cancel => lane.phase \in {"Stopping", "Unknown", "Cancelled"}
CancelNeedsProof == lane.phase = "Cancelled" => lane.cancelProof /\ lane.live = 0
TerminalReleasesSeat == lane.phase \in Terminal => ~lane.seat /\ lane.live = 0
GateItems == {1, 2}
GateConditions == {"after", "item_released", "deployment", "decision", "owner_device"}
GateInit == \E overlap \in BOOLEAN, eligible \in [GateItems -> BOOLEAN] :
    lane = [overlap |-> overlap, eligible |-> eligible, held |-> [i \in GateItems |-> "none"],
            proof |-> [i \in GateItems |-> "pending"],
            asked |-> [i \in GateItems |-> FALSE],
            question |-> [i \in GateItems |-> FALSE],
            open |-> [i \in GateItems |-> FALSE]]

GateHold(i, condition) ==
    /\ ~lane.open[i] /\ ~lane.asked[i] /\ lane.held[i] = "none"
    /\ lane' = [lane EXCEPT !.held[i] = condition, !.proof[i] = "pending"]

GateProof(i) ==
    /\ lane.held[i] \in GateConditions /\ lane.proof[i] = "pending"
    /\ lane' = [lane EXCEPT !.proof[i] = "ready"]

GateImpossible(i) ==
    /\ lane.held[i] \in GateConditions \ {"after", "owner_device"} /\ lane.proof[i] = "pending"
    /\ lane' = [lane EXCEPT !.proof[i] = "impossible"]

GateAvailable(i) ==
    /\ ~lane.eligible[i]
    /\ lane' = [lane EXCEPT !.eligible[i] = TRUE]

GateQuestion(i) ==
    /\ lane.held[i] # "none" /\ lane.proof[i] = "impossible" /\ ~lane.open[i] /\ lane.eligible[i]
    /\ lane' = [lane EXCEPT !.held[i] = "none", !.proof[i] = "pending", !.asked[i] = TRUE,
                 !.question[i] = TRUE]

GateAnswer(i) ==
    /\ lane.question[i]
    /\ lane' = [lane EXCEPT !.asked[i] = FALSE, !.question[i] = FALSE]

GateSupersede(i) ==
    /\ lane.question[i]
    /\ lane' = [lane EXCEPT !.asked[i] = (Mutation = "planner-dead-question"), !.question[i] = FALSE]

GateRelease(i) ==
    /\ lane.held[i] # "none" /\ lane.proof[i] = "ready"
    /\ lane' = [lane EXCEPT !.held[i] = "none", !.proof[i] = "pending"]

GateManualClear(i) ==
    /\ lane.held[i] # "none"
    /\ lane' = [lane EXCEPT !.held[i] = "none", !.proof[i] = "pending"]

GateReserve(i) ==
    /\ lane.eligible[i] /\ ~lane.open[i] /\ (Mutation = "planner-no-hold" \/ lane.held[i] = "none")
    /\ (Mutation = "planner-no-question" \/ ~lane.asked[i])
    /\ (Mutation = "planner-no-exclusion" \/ ~lane.overlap \/ ~lane.open[3-i])
    /\ lane' = [lane EXCEPT !.open[i] = TRUE]

GateSettle(i) ==
    /\ lane.open[i]
    /\ lane' = [lane EXCEPT !.open[i] = FALSE]

GateNext == \E i \in GateItems :
    (\E condition \in GateConditions : GateHold(i, condition))
    \/ GateProof(i) \/ GateImpossible(i) \/ GateAvailable(i) \/ GateQuestion(i) \/ GateAnswer(i)
    \/ GateSupersede(i) \/ GateRelease(i) \/ GateManualClear(i) \/ GateReserve(i) \/ GateSettle(i)

GateOneWriter == lane.overlap => ~(lane.open[1] /\ lane.open[2])
GateNoWorkDuringHold == \A i \in GateItems : (lane.held[i] # "none" \/ lane.asked[i]) => ~lane.open[i]
GateAskedCanBeAnswered == \A i \in GateItems : lane.asked[i] => lane.question[i]

PauseItems == {1, 2}
PauseInit == lane = [paused |-> TRUE, reserved |-> {}, accepted |-> {}]
PauseResting == IF lane.paused THEN lane.reserved \cap {1} ELSE {}
PausePlanned == lane.accepted \cup (lane.reserved \ PauseResting)

PauseReserve(i) ==
    /\ i \notin lane.accepted \cup lane.reserved
    /\ Cardinality(PausePlanned) < 1
    /\ lane' = [lane EXCEPT !.reserved = @ \cup {i}]

PauseAccept(i) ==
    /\ i \in lane.reserved
    /\ ~(lane.paused /\ i = 1)
    /\ (Mutation = "pause-overbook" \/ Cardinality(lane.accepted) < 1)
    /\ lane' = [lane EXCEPT !.reserved = @ \ {i}, !.accepted = @ \cup {i}]

PauseFinish(i) ==
    /\ i \in lane.accepted
    /\ lane' = [lane EXCEPT !.accepted = @ \ {i}]

PauseToggle ==
    lane' = [lane EXCEPT !.paused = ~@]

PauseNext == PauseToggle \/ (\E i \in PauseItems : PauseReserve(i) \/ PauseAccept(i) \/ PauseFinish(i))
PauseCapacity == Cardinality(lane.accepted) <= 1
=======================================================================
