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

Init == /\ proof \in {"missing", "received", "answered"}
        /\ controlled \in BOOLEAN /\ held = TRUE /\ recovered = FALSE
        /\ active \in BOOLEAN /\ ready \in BOOLEAN
        /\ request = "none" /\ elapsed = FALSE /\ told = FALSE
        /\ notices = 0 /\ starts = 0
Recover == /\ ~recovered /\ recovered' = TRUE
           /\ held' = ~(CheckRestored /\ verified)
           /\ UNCHANGED <<proof, controlled, active, ready, rotation>>
Request == /\ request = "none" /\ request' = "pending"
           /\ UNCHANGED <<input, active, ready, elapsed, told, notices, starts>>
Idle == /\ active /\ active' = FALSE /\ UNCHANGED <<input, ready, rotation>>
Ready == /\ ~ready /\ ready' = TRUE /\ UNCHANGED <<input, active, rotation>>
Minute == /\ request = "pending" /\ blocked /\ ~elapsed /\ elapsed' = TRUE
          /\ UNCHANGED <<input, active, ready, request, told, notices, starts>>
Notify == /\ request = "pending" /\ blocked /\ elapsed /\ ~told
          /\ notices' = 1
          /\ UNCHANGED <<input, active, ready, request, elapsed, told, starts>>
Remember == /\ notices = 1 /\ ~told /\ told' = TRUE
            /\ UNCHANGED <<input, active, ready, request, elapsed, notices, starts>>
Retry == /\ request = "pending" /\ ~told /\ notices = 1 /\ elapsed' = FALSE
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
        /\ starts <= 1 /\ notices <= 1 /\ (told => notices = 1)
Progress == (verified ~> (starts = 1)) /\ (~verified ~> (notices = 1))
=============================================================================
