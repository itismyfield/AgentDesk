---------------------------- MODULE Rotation ----------------------------
EXTENDS Naturals, FiniteSets
CONSTANT CheckRestored
VARIABLES proof, controlled, held, recovered, active, ready, request,
          elapsed, round, notices, starts
vars == <<proof, controlled, held, recovered, active, ready, request,
          elapsed, round, notices, starts>>
input == <<proof, controlled, held, recovered>>
rotation == <<request, elapsed, round, notices, starts>>
verified == proof = "answered" /\ ~controlled
blocked == held \/ active \/ ~ready
Reasons == {"not_ready", "active", "input"}
reason == IF ~ready THEN "not_ready" ELSE IF active THEN "active" ELSE "input"
empty == [r \in Reasons |-> 0]
told == {r \in Reasons : notices[r] > 0}

Init == /\ proof \in {"missing", "received", "answered"}
        /\ controlled \in BOOLEAN /\ held = TRUE /\ recovered = FALSE
        /\ active \in BOOLEAN /\ ready \in BOOLEAN
        /\ request = "none" /\ elapsed = FALSE /\ round = 1
        /\ notices = empty /\ starts = 0
Recover == /\ ~recovered /\ recovered' = TRUE
           /\ held' = ~(CheckRestored /\ verified)
           /\ UNCHANGED <<proof, controlled, active, ready, rotation>>
Request == /\ request = "none" /\ request' = "pending"
           /\ UNCHANGED <<input, active, ready, elapsed, round, notices, starts>>
Idle == /\ active /\ active' = FALSE /\ UNCHANGED <<input, ready, rotation>>
Ready == /\ ~ready /\ ready' = TRUE /\ UNCHANGED <<input, active, rotation>>
Minute == /\ request = "pending" /\ blocked /\ ~elapsed /\ elapsed' = TRUE
          /\ UNCHANGED <<input, active, ready, request, round, notices, starts>>
Notify == /\ request = "pending" /\ blocked /\ elapsed
          /\ reason \notin told /\ Cardinality(told) < 2
          /\ notices' = [notices EXCEPT ![reason] = @ + 1]
          /\ UNCHANGED <<input, active, ready, request, elapsed, round, starts>>
Retry == /\ request = "pending" /\ UNCHANGED vars
Fail == /\ request = "pending" /\ blocked /\ round = 1 /\ told # {}
        /\ request' = "failed"
        /\ UNCHANGED <<input, active, ready, elapsed, round, notices, starts>>
Reopen == /\ request = "failed" /\ request' = "pending" /\ round' = 2
          /\ elapsed' = FALSE /\ notices' = empty
          /\ UNCHANGED <<input, active, ready, starts>>
Start == /\ request = "pending" /\ ~blocked
         /\ request' = "done" /\ starts' = starts + 1
         /\ UNCHANGED <<input, active, ready, elapsed, round, notices>>
Next == Recover \/ Request \/ Idle \/ Ready \/ Minute \/ Notify
        \/ Retry \/ Fail \/ Reopen \/ Start
Spec == Init /\ [][Next]_vars /\ WF_vars(Recover) /\ WF_vars(Request)
             /\ WF_vars(Idle) /\ WF_vars(Ready) /\ WF_vars(Minute)
             /\ WF_vars(Notify) /\ WF_vars(Reopen) /\ WF_vars(Start)
Safe == /\ (~verified => held) /\ (starts > 0 => ~blocked)
        /\ starts <= 1 /\ Cardinality(told) <= 2 /\ (\A r \in Reasons : notices[r] <= 1)
        /\ (~elapsed => told = {})
Progress == (verified ~> (starts = 1)) /\ (~verified ~> ("input" \in told \/ Cardinality(told) = 2))
=============================================================================
