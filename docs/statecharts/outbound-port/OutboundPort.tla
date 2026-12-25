---------------------------- MODULE OutboundPort ----------------------------
\* Outbound delivery: intent -> reservation -> nonce -> post -> receipt.
\* Conv says where the dedup key is built from the target ids: "serenity" is the
\* key built from Serenity ids, "domain" is the key built from value ids after the
\* adapter converts them, "lossy" is a conversion that drops the thread parent.
EXTENDS Naturals, FiniteSets
CONSTANTS Conv, Nonce, Ambiguous, Mut, MaxRestarts

Intents == {"a", "b"}            \* Thread{p1,t} and Thread{p2,t}, same event ids
Tries == {1, 2}                  \* a second request for the same intent
Reqs == Intents \X Tries
NoReq == <<"none", 0>>
Key(i) == IF Conv = "lossy" THEN "t" ELSE i
Keys == {Key(i) : i \in Intents}
Outcomes == {"none", "sent", "duplicate", "skip", "transient", "permanent"}

VARIABLES pc, outcome, shown, retried, dedup, holder, store, posts, nonceSeen, restarts, unreserved
VARIABLES scenario, manual, kill
baseVars == <<pc, outcome, shown, retried, dedup, holder, store, posts, nonceSeen, restarts, unreserved>>

vars == <<baseVars, scenario, manual, kill>>

Init ==
    /\ scenario \in IF Mut \in {"before_plan", "bound_plan"} THEN {"base","manual","kill"} ELSE {"base"}
    /\ manual = [stage |-> "new", bound |-> "none", request |-> "a", ack |-> 0,
                 cursor |-> 0, retries |-> 0, mixed |-> FALSE, mismatchPosts |-> 0,
                 repeated |-> FALSE, rejected |-> FALSE]
    /\ kill = [stage |-> "entry", http |-> FALSE, issued |-> FALSE, used |-> FALSE,
               same |-> TRUE, legacy |-> TRUE, effects |-> 0, retries |-> 0]
    /\ pc = [r \in Reqs |-> "idle"]
    /\ outcome = [r \in Reqs |-> "none"]
    /\ shown = [r \in Reqs |-> "none"]
    /\ retried = [r \in Reqs |-> FALSE]
    /\ dedup = [k \in Keys |-> "free"]
    /\ holder = [k \in Keys |-> NoReq]
    /\ store = [k \in Keys |-> "none"]
    /\ posts = [i \in Intents |-> 0]
    /\ nonceSeen = [i \in Intents |-> FALSE]
    /\ restarts = 0
    /\ unreserved = FALSE

TypeOK ==
    /\ pc \in [Reqs -> {"idle", "waiting", "sending", "done"}]
    /\ outcome \in [Reqs -> Outcomes]
    /\ dedup \in [Keys -> {"free", "inflight", "delivered"}]
    /\ posts \in [Intents -> 0..4]

Finish(r, o, s) ==
    /\ pc' = [pc EXCEPT ![r] = "done"]
    /\ outcome' = [outcome EXCEPT ![r] = o]
    /\ shown' = [shown EXCEPT ![r] = s]

\* deliver_outbound_with_overrides: reserve the key, or replay a stored receipt.
Reserve(r) ==
    LET i == r[1] k == Key(i) IN
    /\ pc[r] = "idle"
    /\ IF Mut = "no_reserve"
       THEN /\ pc' = [pc EXCEPT ![r] = "sending"]
            /\ UNCHANGED <<outcome, shown, dedup, holder, store>>
       ELSE CASE dedup[k] = "delivered" ->
                    /\ Finish(r, "duplicate", store[k])
                    /\ UNCHANGED <<dedup, holder, store>>
              [] dedup[k] = "inflight" ->
                    /\ pc' = [pc EXCEPT ![r] = "waiting"]
                    /\ UNCHANGED <<outcome, shown, dedup, holder, store>>
              [] OTHER ->
                    /\ pc' = [pc EXCEPT ![r] = "sending"]
                    /\ holder' = [holder EXCEPT ![k] = r]
                    /\ IF Mut = "record_before_post"
                       THEN /\ dedup' = [dedup EXCEPT ![k] = "delivered"]
                            /\ store' = [store EXCEPT ![k] = i]
                       ELSE /\ dedup' = [dedup EXCEPT ![k] = "inflight"]
                            /\ UNCHANGED store
                    /\ UNCHANGED <<outcome, shown>>
    /\ UNCHANGED <<retried, posts, nonceSeen, restarts, unreserved>>

\* wait_for_delivery: Delivered, Released (loop again) or TimedOut (Skip).
Wait(r) ==
    LET k == Key(r[1]) IN
    /\ pc[r] = "waiting"
    /\ CASE dedup[k] = "delivered" ->
              /\ Finish(r, "duplicate", store[k])
         [] dedup[k] = "free" ->
              /\ pc' = [pc EXCEPT ![r] = "idle"]
              /\ UNCHANGED <<outcome, shown>>
         [] OTHER -> Finish(r, "skip", "none")
    /\ UNCHANGED <<retried, dedup, holder, store, posts, nonceSeen, restarts, unreserved>>

\* Discord creates a message unless an enforced nonce was already seen.
Created(i) ==
    /\ posts' = [posts EXCEPT ![i] = IF Nonce = "enforced" /\ nonceSeen[i] THEN @ ELSE @ + 1]
    /\ nonceSeen' = [nonceSeen EXCEPT ![i] = TRUE]

Release(k, r) ==
    IF holder[k] = r /\ dedup[k] = "inflight"
    THEN /\ dedup' = [dedup EXCEPT ![k] = "free"]
         /\ holder' = [holder EXCEPT ![k] = NoReq]
    ELSE UNCHANGED <<dedup, holder>>

\* Every post attempt records whether the request held the reservation for its key.
PostAttempt(r) == unreserved' = (unreserved \/ holder[Key(r[1])] # r)

SendOk(r) ==
    LET i == r[1] k == Key(i) IN
    /\ pc[r] = "sending"
    /\ PostAttempt(r)
    /\ Created(i)
    /\ dedup' = [dedup EXCEPT ![k] = "delivered"]
    /\ store' = [store EXCEPT ![k] = i]
    /\ holder' = [holder EXCEPT ![k] = NoReq]
    /\ Finish(r, "sent", i)
    /\ UNCHANGED <<retried, restarts>>

SendFail(r) ==
    LET i == r[1] k == Key(i) IN
    /\ pc[r] = "sending"
    /\ PostAttempt(r)
    /\ \E o \in {"transient", "permanent"}: Finish(r, o, "none")
    /\ Release(k, r)
    /\ UNCHANGED <<retried, store, posts, nonceSeen, restarts>>

\* No HTTP response although Discord created the message.
SendAmbiguous(r) ==
    LET i == r[1] k == Key(i) IN
    /\ Ambiguous
    /\ pc[r] = "sending"
    /\ PostAttempt(r)
    /\ Created(i)
    /\ Finish(r, "transient", "none")
    /\ Release(k, r)
    /\ UNCHANGED <<retried, store, restarts>>

\* TransientFailure keeps retry authority with the durable caller.
Retry(r) ==
    /\ pc[r] = "done" /\ outcome[r] = "transient" /\ ~retried[r]
    /\ pc' = [pc EXCEPT ![r] = "idle"]
    /\ outcome' = [outcome EXCEPT ![r] = "none"]
    /\ retried' = [retried EXCEPT ![r] = TRUE]
    /\ UNCHANGED <<shown, dedup, holder, store, posts, nonceSeen, restarts, unreserved>>

\* The in-memory deduper is lost; the durable caller drives open requests again.
Restart ==
    /\ restarts < MaxRestarts
    /\ restarts' = restarts + 1
    /\ dedup' = [k \in Keys |-> "free"]
    /\ holder' = [k \in Keys |-> NoReq]
    /\ store' = [k \in Keys |-> "none"]
    /\ pc' = [r \in Reqs |-> IF pc[r] = "done" THEN "done" ELSE "idle"]
    /\ UNCHANGED <<outcome, shown, retried, posts, nonceSeen, unreserved>>

BaseNext ==
    \/ \E r \in Reqs: Reserve(r) \/ Wait(r) \/ SendOk(r) \/ SendFail(r)
                      \/ SendAmbiguous(r) \/ Retry(r)
    \/ Restart
    \/ (\A r \in Reqs: pc[r] = "done") /\ UNCHANGED baseVars

ManualReserve ==
    /\ manual.stage = "new"
    /\ manual' = [manual EXCEPT !.stage = "sending", !.bound = manual.request]

ManualPost ==
    /\ manual.stage = "sending"
    /\ manual' = [manual EXCEPT !.stage = "posted",
          !.repeated = @ \/ manual.cursor < manual.ack,
          !.mismatchPosts = IF manual.request # manual.bound THEN @ + 1 ELSE @]

ManualReceipt ==
    /\ manual.stage = "posted"
    /\ manual' = [manual EXCEPT !.ack = @ + 1, !.cursor = @ + 1,
                  !.stage = IF manual.ack = 1 THEN "complete" ELSE "sending"]

ManualRelease ==
    /\ manual.stage = "posted" /\ manual.retries = 0
    /\ manual' = [manual EXCEPT !.stage = "released"]

ManualRetry(plan) ==
    /\ manual.stage \in {"sending","posted","released","complete"}
    /\ (manual.retries = 0 \/ (manual.rejected /\ manual.stage = "released" /\ plan = manual.bound))
    /\ IF plan # manual.bound /\ Mut = "bound_plan"
       THEN manual' = [manual EXCEPT !.rejected = TRUE, !.retries = 1]
       ELSE IF manual.stage \in {"sending","posted"}
            THEN manual' = [manual EXCEPT !.retries = 1]
            ELSE manual' = [manual EXCEPT !.request = plan, !.retries = 1,
                 !.mixed = manual.ack > 0 /\ manual.bound # plan,
                 !.cursor = manual.ack,
                 !.stage = IF manual.ack = 2 THEN "complete" ELSE "sending"]

ManualNext ==
    \/ ManualReserve \/ ManualPost \/ ManualReceipt \/ ManualRelease
    \/ \E plan \in Intents: ManualRetry(plan)
    \/ manual.stage = "complete" /\ UNCHANGED manual

Entry ==
    /\ kill.stage = "entry"
    /\ \E legacy \in BOOLEAN, via \in {"http","full","untrusted"}:
        kill' = [kill EXCEPT !.legacy = legacy, !.http = (via = "http"),
                 !.issued = (via = "full"),
                 !.stage = CASE via = "http" -> "ready" [] via = "full" -> "issued" [] OTHER -> "reject"]
Forward ==
    /\ kill.stage = "issued"
    /\ \E dest \in {"local","owner","old"}:
        kill' = [kill EXCEPT !.stage = CASE dest = "local" -> "ready"
                 [] dest = "owner" -> "wire" [] OTHER -> "reject"]
Verify ==
    /\ kill.stage = "wire"
    /\ \E valid \in BOOLEAN:
        kill' = [kill EXCEPT !.stage = IF valid /\ ~kill.used THEN "verified" ELSE "reject"]
Consume ==
    /\ kill.stage = "verified"
    /\ kill' = [kill EXCEPT !.used = TRUE, !.stage = "ready"]
Replace ==
    /\ kill.effects = 0
    /\ kill.stage \in {"issued","wire","verified","ready"} /\ kill.same
    /\ kill' = [kill EXCEPT !.same = FALSE]
Apply ==
    /\ kill.stage = "ready"
    /\ IF kill.same /\ (kill.http \/ kill.legacy)
       THEN \E retry \in 0..1: kill' = [kill EXCEPT !.stage = "done",
              !.effects = @ + 1, !.retries = @ + retry]
       ELSE kill' = [kill EXCEPT !.stage = "reject"]
Replay ==
    /\ kill.stage = "done" /\ kill.used
    /\ kill' = [kill EXCEPT !.stage = "wire"]
KillNext ==
    \/ Entry \/ Forward \/ Verify \/ Consume \/ Replace \/ Apply \/ Replay
    \/ kill.stage \in {"done","reject"} /\ UNCHANGED kill

Next ==
    \/ scenario = "base" /\ BaseNext /\ UNCHANGED <<manual,kill,scenario>>
    \/ scenario = "manual" /\ ManualNext /\ UNCHANGED <<baseVars,kill,scenario>>
    \/ scenario = "kill" /\ KillNext /\ UNCHANGED <<baseVars,manual,scenario>>

Spec == Init /\ [][Next]_vars
        /\ \A r \in Reqs: WF_baseVars(scenario = "base" /\ Reserve(r))
                         /\ WF_baseVars(scenario = "base" /\ Wait(r))
                         /\ WF_baseVars(scenario = "base" /\ (SendOk(r) \/ SendFail(r) \/ SendAmbiguous(r)))
        /\ WF_manual(scenario = "manual" /\ ManualNext)
        /\ WF_kill(scenario = "kill" /\ KillNext)

NoMixedReceipts == ~manual.mixed
MismatchNoPost == manual.mismatchPosts = 0
ReuseConfirmed == ~manual.repeated /\ manual.ack <= 2
PermitSafety ==
    /\ kill.retries <= kill.effects /\ kill.effects <= 1
    /\ kill.effects > 0 => kill.same /\ (kill.http \/ (kill.issued /\ kill.legacy))

NoDuplicatePost == \A i \in Intents: posts[i] <= 1
NoSuccessWithoutReceipt ==
    \A r \in Reqs: outcome[r] \in {"sent", "duplicate"} => shown[r] = r[1] /\ posts[r[1]] >= 1
NoPostWithoutReservation == ~unreserved
NoSilentLoss ==
    \A i \in Intents:
        (\A n \in Tries: pc[<<i, n>>] = "done")
            => posts[i] >= 1 \/ \E n \in Tries: outcome[<<i, n>>] \in {"transient", "permanent"}
EveryRequestSettles ==
    <>(CASE scenario = "base" -> (\A r \in Reqs: pc[r] = "done")
       [] scenario = "manual" -> manual.stage = "complete"
       [] OTHER -> kill.stage \in {"done","reject"})
=============================================================================
