---------------------------- MODULE Rotation ----------------------------
EXTENDS Naturals
CONSTANT CheckRestored
VARIABLES proof, controlled, held, recovered, active, ready, request,
          elapsed, told, notices, starts
vars == <<proof, controlled, held, recovered, active, ready, request,
          elapsed, told, notices, starts>>
input == <<proof, controlled, held, recovered>>
rotation == <<request, elapsed, told, notices, starts>>
verified == proof = "answered" /\ ~controlled
blocked == held \/ active \/ ~ready
Reasons == {"not_ready", "active", "input"}
reason == IF ~ready THEN "not_ready" ELSE IF active THEN "active" ELSE "input"
sent == {r \in Reasons : notices[r] = 1}

Init == /\ proof \in {"missing", "received", "answered"}
        /\ controlled \in BOOLEAN /\ held = TRUE /\ recovered = FALSE
        /\ active \in BOOLEAN /\ ready \in BOOLEAN
        /\ request = "none" /\ elapsed = FALSE /\ told = {}
        /\ notices = [r \in Reasons |-> 0] /\ starts = 0
Recover == /\ ~recovered /\ recovered' = TRUE
           /\ held' = ~(CheckRestored /\ verified)
           /\ UNCHANGED <<proof, controlled, active, ready, rotation>>
Request == /\ request = "none" /\ request' = "pending"
           /\ UNCHANGED <<input, active, ready, elapsed, told, notices, starts>>
Idle == /\ active /\ active' = FALSE /\ UNCHANGED <<input, ready, rotation>>
Ready == /\ ~ready /\ ready' = TRUE /\ UNCHANGED <<input, active, rotation>>
Minute == /\ request = "pending" /\ blocked /\ ~elapsed /\ elapsed' = TRUE
          /\ UNCHANGED <<input, active, ready, request, told, notices, starts>>
Notify == /\ request = "pending" /\ blocked /\ elapsed /\ reason \notin told
          /\ notices' = [notices EXCEPT ![reason] = 1]
          /\ UNCHANGED <<input, active, ready, request, elapsed, told, starts>>
Remember == /\ \E r \in (sent \ told) : told' = told \cup {r}
            /\ UNCHANGED <<input, active, ready, request, elapsed, notices, starts>>
Retry == /\ request = "pending" /\ sent # told /\ elapsed' = FALSE
         /\ UNCHANGED <<input, active, ready, request, told, notices, starts>>
Start == /\ request = "pending" /\ ~blocked
         /\ request' = "done" /\ starts' = starts + 1
         /\ UNCHANGED <<input, active, ready, elapsed, told, notices>>
Next == Recover \/ Request \/ Idle \/ Ready \/ Minute \/ Notify \/ Remember
        \/ Retry \/ Start
Spec == Init /\ [][Next]_vars /\ WF_vars(Recover) /\ WF_vars(Request)
             /\ WF_vars(Idle) /\ WF_vars(Ready) /\ WF_vars(Minute)
             /\ WF_vars(Notify) /\ WF_vars(Remember) /\ WF_vars(Start)
Safe == /\ (~verified => held) /\ (starts > 0 => ~blocked)
        /\ starts <= 1 /\ told \subseteq sent /\ (\A r \in Reasons : notices[r] <= 1)
Progress == (verified ~> (starts = 1)) /\ (~verified ~> ("input" \in sent))
=============================================================================
