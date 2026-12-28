------------------------- MODULE ModeInputs -------------------------
EXTENDS Naturals, Sequences
CONSTANT Ordered
VARIABLES phase, oldBusy, arrived, queued, joined, handed, running, finished
vars == <<phase, oldBusy, arrived, queued, joined, handed, running, finished>>
Settled == phase \in {"new", "old"}
Init == /\ phase = "checking" /\ oldBusy = TRUE /\ arrived = 0
        /\ queued = <<>> /\ joined = <<>> /\ handed = 0 /\ running = 0 /\ finished = <<>>
CanJoin == phase = "old" /\ oldBusy /\ (~Ordered \/ queued = <<>>)
Accept == /\ arrived < 2 /\ arrived' = arrived + 1
          /\ IF CanJoin
             THEN /\ joined' = Append(joined, arrived') /\ UNCHANGED queued
             ELSE /\ queued' = Append(queued, arrived') /\ UNCHANGED joined
          /\ UNCHANGED <<phase, oldBusy, handed, running, finished>>
UnreadableQueue == /\ Ordered /\ phase = "old" /\ oldBusy /\ arrived < 2
                   /\ arrived' = arrived + 1 /\ queued' = Append(queued, arrived')
                   /\ UNCHANGED <<phase, oldBusy, joined, handed, running, finished>>
Switch == /\ phase = "checking" /\ phase' = "opening" /\ oldBusy' = FALSE
          /\ UNCHANGED <<arrived, queued, joined, handed, running, finished>>
Resolve == /\ phase \in {"checking", "opening"}
           /\ phase' \in IF phase = "checking" THEN {"old"} ELSE {"new", "old"}
           /\ UNCHANGED <<oldBusy, arrived, queued, joined, handed, running, finished>>
OldEnds == /\ oldBusy /\ oldBusy' = FALSE
           /\ finished' = finished \o [i \in 1..Len(joined) |-> <<joined[i], "old">>]
           /\ joined' = <<>>
           /\ UNCHANGED <<phase, arrived, queued, handed, running>>
Handoff == /\ Settled /\ ~oldBusy /\ queued # <<>> /\ handed = 0 /\ running = 0
           /\ handed' = Head(queued) /\ queued' = Tail(queued)
           /\ UNCHANGED <<phase, oldBusy, arrived, joined, running, finished>>
Start == /\ handed # 0 /\ running' = handed /\ handed' = 0
         /\ UNCHANGED <<phase, oldBusy, arrived, queued, joined, finished>>
Finish == /\ running # 0 /\ finished' = Append(finished, <<running, phase>>)
          /\ running' = 0 /\ UNCHANGED <<phase, oldBusy, arrived, queued, joined, handed>>
Done == /\ Settled /\ ~oldBusy /\ arrived = 2 /\ queued = <<>> /\ joined = <<>>
        /\ handed = 0 /\ running = 0 /\ UNCHANGED vars
Next == Accept \/ UnreadableQueue \/ Switch \/ Resolve \/ OldEnds \/ Handoff \/ Start \/ Finish \/ Done
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)
NoEarlyJoin == phase # "old" => joined = <<>>
InOrder == \A i \in 1..Len(finished) : finished[i] = <<i, phase>>
Owned == queued \o joined \o (IF handed = 0 THEN <<>> ELSE <<handed>>)
          \o (IF running = 0 THEN <<>> ELSE <<running>>)
          \o [i \in 1..Len(finished) |-> finished[i][1]]
Accounted == Len(Owned) = arrived
Once == /\ \A i \in 1..Len(Owned): Owned[i] \in 1..arrived
        /\ \A i,j \in 1..Len(Owned): i # j => Owned[i] # Owned[j]
EventuallyAnswered == <>(Len(finished) = 2)
===================================================================
