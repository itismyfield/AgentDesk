---- MODULE DelegationSettlement ----
EXTENDS Integers, TLC
CONSTANT Fault
VARIABLES phase, probe, owner, target, execution, expected, stopped, dropped,
          outcome, answer, status, mode, cards, body, woke

vars == <<phase, probe, owner, target, execution, expected, stopped, dropped,
           outcome, answer, status, mode, cards, body, woke>>
modes == {"server_card", "secretary", "worker_direct"}
outcomes == {"success", "partial", "failed", "cancelled", "empty"}

Init ==
    /\ phase = "accepted"
    /\ probe = "none"
    /\ owner \in BOOLEAN
    /\ target \in BOOLEAN
    /\ execution = 0
    /\ expected = 0
    /\ stopped = 0
    /\ dropped = FALSE
    /\ outcome = "unset"
    /\ answer = FALSE
    /\ status = "unset"
    /\ mode \in modes
    /\ cards = 0
    /\ body = {}
    /\ woke = FALSE

ObserveWaiting ==
    /\ phase = "accepted"
    /\ probe = "none"
    /\ probe' = "waiting"
    /\ UNCHANGED <<phase, owner, target, execution, expected, stopped, dropped,
                   outcome, answer, status, mode, cards, body, woke>>

Start ==
    /\ phase = "accepted"
    /\ phase' = "running"
    /\ execution' = 1
    /\ UNCHANGED <<probe, owner, target, expected, stopped, dropped,
                   outcome, answer, status, mode, cards, body, woke>>

Authority == (owner /\ target) \/ Fault = "foreign"

CancelWaiting ==
    /\ phase = "accepted"
    /\ probe = "waiting"
    /\ Authority
    /\ phase' = "settled"
    /\ dropped' = TRUE
    /\ outcome' = "cancelled"
    /\ status' = "cancelled"
    /\ UNCHANGED <<probe, owner, target, execution, expected, stopped,
                   answer, mode, cards, body, woke>>

QueueMiss ==
    /\ phase = "running"
    /\ probe = "waiting"
    /\ probe' = "missed"
    /\ UNCHANGED <<phase, owner, target, execution, expected, stopped, dropped,
                   outcome, answer, status, mode, cards, body, woke>>

RefreshFence ==
    /\ phase = "running"
    /\ probe \in {"none", "missed"}
    /\ probe' = "fenced"
    /\ expected' = execution
    /\ UNCHANGED <<phase, owner, target, execution, stopped, dropped,
                   outcome, answer, status, mode, cards, body, woke>>

Rotate ==
    /\ phase = "running"
    /\ execution = 1
    /\ expected = 1
    /\ execution' = 2
    /\ UNCHANGED <<phase, probe, owner, target, expected, stopped, dropped,
                   outcome, answer, status, mode, cards, body, woke>>

CancelExecution ==
    /\ phase = "running"
    /\ probe = "fenced"
    /\ Authority
    /\ (execution = expected \/ Fault = "unfenced")
    /\ phase' = "settled"
    /\ stopped' = execution
    /\ outcome' = "cancelled"
    /\ status' = "cancelled"
    /\ UNCHANGED <<probe, owner, target, execution, expected, dropped,
                   answer, mode, cards, body, woke>>

Finish ==
    /\ phase = "running"
    /\ phase' = "settled"
    /\ outcome' \in outcomes
    /\ answer' = (outcome' \in {"success", "partial"})
    /\ status' = IF outcome' = "empty"
                 THEN IF Fault = "empty_success" THEN "success" ELSE "partial"
                 ELSE outcome'
    /\ UNCHANGED <<probe, owner, target, execution, expected, stopped, dropped,
                   mode, cards, body, woke>>

Publish ==
    /\ phase = "settled"
    /\ (cards = 0 \/ (Fault = "duplicate" /\ cards = 1))
    /\ cards' = cards + 1
    /\ body' = IF Fault = "two_reporters" THEN modes ELSE {mode}
    /\ UNCHANGED <<phase, probe, owner, target, execution, expected, stopped, dropped,
                   outcome, answer, status, mode, woke>>

CheckDeadline ==
    /\ phase \in {"accepted", "running"}
    /\ ~woke
    /\ woke' = TRUE
    /\ UNCHANGED <<phase, probe, owner, target, execution, expected, stopped, dropped,
                   outcome, answer, status, mode, cards, body>>

Next == ObserveWaiting \/ Start \/ CancelWaiting \/ QueueMiss \/ RefreshFence \/ Rotate
        \/ CancelExecution \/ Finish \/ Publish \/ CheckDeadline
Spec == Init /\ [][Next]_vars /\ WF_vars(Publish)

NonemptySuccess == status = "success" => answer
AuthorizedStop == (stopped # 0 \/ dropped) => owner /\ target
ExecutionFence == stopped # 0 => stopped = expected
OneCard == cards <= 1
OneReporter == cards # 0 => body = {mode}
SettlementPublishes == phase = "settled" ~> cards = 1
====
