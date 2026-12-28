------------------------- MODULE ModeInputs -------------------------
EXTENDS Naturals, Sequences
CONSTANT Early
VARIABLES phase, arrived, queued, joined, handed, running, finished
vars == <<phase, arrived, queued, joined, handed, running, finished>>
Settled == phase \in {"new", "old"}
Init == /\ phase = "checking" /\ arrived = 0 /\ queued = <<>>
        /\ joined = <<>> /\ handed = 0 /\ running = 0 /\ finished = <<>>
Accept == /\ arrived < 2 /\ arrived' = arrived + 1
          /\ IF phase = "checking" /\ ~Early
             THEN /\ joined' = Append(joined, arrived') /\ UNCHANGED queued
             ELSE /\ queued' = Append(queued, arrived') /\ UNCHANGED joined
          /\ UNCHANGED <<phase, handed, running, finished>>
Switch == /\ phase = "checking" /\ phase' = "opening"
          /\ UNCHANGED <<arrived, queued, joined, handed, running, finished>>
Resolve == /\ phase \in {"checking", "opening"}
           /\ phase' \in IF phase = "checking" THEN {"old"} ELSE {"new", "old"}
           /\ UNCHANGED <<arrived, queued, joined, handed, running, finished>>
Handoff == /\ Settled /\ queued # <<>> /\ handed = 0 /\ running = 0
           /\ handed' = Head(queued) /\ queued' = Tail(queued)
           /\ UNCHANGED <<phase, arrived, joined, running, finished>>
Start == /\ handed # 0 /\ running' = handed /\ handed' = 0
         /\ UNCHANGED <<phase, arrived, queued, joined, finished>>
Finish == /\ running # 0 /\ finished' = Append(finished, <<running,phase>>)
          /\ running' = 0 /\ UNCHANGED <<phase, arrived, queued, joined, handed>>
Done == /\ Settled /\ arrived = 2 /\ queued = <<>> /\ handed = 0 /\ running = 0
        /\ UNCHANGED vars
Next == Accept \/ Switch \/ Resolve \/ Handoff \/ Start \/ Finish \/ Done
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)
NoOldJoin == joined = <<>>
InOrder == \A i \in 1..Len(finished) : finished[i] = <<i,phase>>
Accounted == arrived = Len(finished) + Len(queued) + (IF handed = 0 THEN 0 ELSE 1) + (IF running = 0 THEN 0 ELSE 1)
EventuallyAnswered == <>(Len(finished) = 2)
===================================================================
