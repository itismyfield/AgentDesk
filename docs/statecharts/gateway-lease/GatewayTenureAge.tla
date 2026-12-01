------------------------------ MODULE GatewayTenureAge ------------------------------
\* The catch-up age window across one provisional gateway tenure, in 30 s units.
\* A message is created at `created`; the tenure first refuses history at TStart and settles
\* T later (SETTLE_AFTER 150 s, tenure_gate.rs); the first sweep after it runs within one poll
\* (60 s, spawns.rs:526). Phase 1 drops a message older than Limit (300 s, catch_up.rs
\* max_age, classification.rs TooOld); its frontier then also hides it from phase 2.
\* Credit: the sweep subtracts the part of the message's life the tenure spent waiting.
EXTENDS Naturals
CONSTANTS Credit
T == 5
Limit == 10
TStart == 12
Poll == 2
VARIABLES now, created, st, settledAt, outcome
vars == <<now, created, st, settledAt, outcome>>

Max(a, b) == IF a > b THEN a ELSE b
Waited == IF Credit THEN settledAt - Max(created, TStart) ELSE 0
\* Age the sweep sees; created never exceeds settledAt, so Waited is never negative.
SeenAge == now - created - Waited
\* Age not counting the tenure wait.
OwnAge == (now - created) - (settledAt - Max(created, TStart))

Init == /\ now = TStart /\ created \in 0..(TStart + T) /\ st = "prov"
        /\ settledAt = 0 /\ outcome = "none"
Wait == /\ st = "prov" /\ now < TStart + T /\ now' = now + 1
        /\ UNCHANGED <<created, st, settledAt, outcome>>
Settle == /\ st = "prov" /\ now = TStart + T /\ now >= created
          /\ st' = "settled" /\ settledAt' = now /\ UNCHANGED <<now, created, outcome>>
Delay == /\ st = "settled" /\ now < settledAt + Poll /\ now' = now + 1
         /\ UNCHANGED <<created, st, settledAt, outcome>>
Sweep == /\ st = "settled" /\ st' = "done"
         /\ outcome' = IF SeenAge > Limit THEN "tooold" ELSE "recovered"
         /\ UNCHANGED <<now, created, settledAt>>
Next == Wait \/ Settle \/ Delay \/ Sweep
Spec == Init /\ [][Next]_vars

TypeOK == /\ now \in 0..(TStart + T + Poll) /\ created \in 0..(TStart + T)
          /\ st \in {"prov", "settled", "done"} /\ outcome \in {"none", "recovered", "tooold"}
\* A message inside the window apart from the tenure wait is not aged out by that wait.
NoTenureAgeOut == outcome = "tooold" => OwnAge > Limit
\* A message already past the window apart from the wait is not revived.
NoRevival == outcome = "recovered" => OwnAge <= Limit
=============================================================================
