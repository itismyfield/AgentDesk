---------------------- MODULE AgyAcpAutonomousCustody ----------------------
EXTENDS Naturals, Sequences, FiniteSets
CONSTANTS Fault, WatchRuns, MaxOut, MaxReq, MaxInput, MaxCrash
VARIABLES log, alive, seat, watch, journal, fg, input, bad, outs, reqs, inputs, crashes
vars == <<log, alive, seat, watch, journal, fg, input, bad, outs, reqs, inputs, crashes>>

Count(e, n) == Cardinality({i \in 1..n : log[i] = e})
Now == Len(log)
OpenAt(i) == Count("prompt", i-1) > Count("done", i-1)
OpenNow == Count("prompt", Now) > Count("done", Now)
Pending == Count("req", Now) > Count("ans", Now)
Auto(i) == log[i] = "out" /\ ~OpenAt(i)
Cut(i) == log[i] \in {"prompt","done","idle","exit"}
Start(i) == CHOOSE k \in 1..i :
              /\ Auto(k) /\ \A m \in k..i : ~Cut(m)
              /\ \A h \in 1..(k-1) : Auto(h) => \E m \in h..k : Cut(m)
End(k) == LET S == {j \in (k+1)..Now : log[j] \in {"prompt","idle","exit"}}
          IN IF S = {} THEN 0 ELSE CHOOSE j \in S : \A h \in S : j <= h
Starts == {k \in 1..Now : Auto(k) /\ Start(k) = k}
Froms == {j.from : j \in journal}
OpenJournal == \E j \in journal : j.st = "open"

Init == /\ log = <<"prompt">> /\ alive = TRUE /\ seat = "input" /\ watch = "off"
        /\ journal = {} /\ fg = "open" /\ input = "none" /\ bad = FALSE
        /\ outs = 0 /\ reqs = 0 /\ inputs = 0 /\ crashes = 0

Done == /\ alive /\ OpenNow /\ log' = Append(log, "done")
        /\ UNCHANGED <<alive, seat, watch, journal, fg, input, bad, outs, reqs, inputs, crashes>>
Out == /\ alive /\ ~OpenNow /\ outs < MaxOut
       /\ log' = Append(log, "out") /\ outs' = outs + 1
       /\ UNCHANGED <<alive, seat, watch, journal, fg, input, bad, reqs, inputs, crashes>>
Req == /\ alive /\ ~OpenNow /\ ~Pending /\ reqs < MaxReq
       /\ log' = Append(log, "req") /\ reqs' = reqs + 1
       /\ UNCHANGED <<alive, seat, watch, journal, fg, input, bad, outs, inputs, crashes>>
Idle == /\ alive /\ ~OpenNow /\ ~Pending /\ \E k \in Starts : End(k) = 0
        /\ log' = Append(log, "idle")
        /\ UNCHANGED <<alive, seat, watch, journal, fg, input, bad, outs, reqs, inputs, crashes>>
Exit == /\ alive /\ log' = Append(log, "exit") /\ alive' = FALSE /\ seat' = "none"
        /\ watch' = IF watch = "run" THEN "follow" ELSE watch
        /\ UNCHANGED <<journal, fg, input, bad, outs, reqs, inputs, crashes>>
Retire == Exit /\ input = "none" /\ inputs = MaxInput /\ fg = "settled" /\ ~Pending

FgSettle == /\ fg = "open" /\ (~OpenNow \/ ~alive) /\ fg' = "settled"
            /\ seat' = IF seat = "input" THEN "none" ELSE seat
            /\ UNCHANGED <<log, alive, watch, journal, input, bad, outs, reqs, inputs, crashes>>
WatchStart == /\ WatchRuns /\ watch \in {"off","follow"} /\ fg = "settled" /\ alive /\ seat = "none"
              /\ watch' = "run" /\ seat' = "watch"
              /\ UNCHANGED <<log, alive, journal, fg, input, bad, outs, reqs, inputs, crashes>>
WatchFollow == /\ WatchRuns /\ watch = "off" /\ (seat = "input" \/ ~alive)
               /\ watch' = "follow"
               /\ UNCHANGED <<log, alive, seat, journal, fg, input, bad, outs, reqs, inputs, crashes>>
WatchOpen == /\ watch # "off"
             /\ \E k \in Starts \ Froms : journal' = journal \cup {[from |-> k, st |-> "open", upto |-> 0]}
             /\ UNCHANGED <<log, alive, seat, watch, fg, input, bad, outs, reqs, inputs, crashes>>
WatchAnswer == /\ watch = "run" /\ seat = "watch" /\ alive /\ Pending
               /\ log' = Append(log, "ans")
               /\ UNCHANGED <<alive, seat, watch, journal, fg, input, bad, outs, reqs, inputs, crashes>>
WatchSeal == /\ watch # "off"
             /\ \E j \in journal : /\ j.st = "open" /\ End(j.from) # 0
                  /\ journal' = (journal \ {j}) \cup {[j EXCEPT !.st = "sealed", !.upto = End(j.from)]}
             /\ UNCHANGED <<log, alive, seat, watch, fg, input, bad, outs, reqs, inputs, crashes>>

InputArrive == /\ input = "none" /\ inputs < MaxInput /\ alive
               /\ input' = "waiting" /\ inputs' = inputs + 1
               /\ UNCHANGED <<log, alive, seat, watch, journal, fg, bad, outs, reqs, crashes>>
Admits == /\ (Fault = "no-foreground-check" \/ fg = "settled")
          /\ (Fault = "strict-precheck" => ~Pending /\ ~OpenJournal)
InputCheck == /\ input = "waiting" /\ alive /\ Admits /\ input' = "checked"
              /\ journal' = IF Fault = "early-seal"
                            THEN {IF j.st = "open" THEN [j EXCEPT !.st = "sealed", !.upto = Now + 1] ELSE j : j \in journal}
                            ELSE journal
              /\ UNCHANGED <<log, alive, seat, watch, fg, bad, outs, reqs, inputs, crashes>>
InputAttach == /\ input = "checked" /\ alive /\ input' = "attached" /\ seat' = "input"
               /\ watch' = IF watch = "run" THEN "follow" ELSE watch
               /\ UNCHANGED <<log, alive, journal, fg, bad, outs, reqs, inputs, crashes>>
InputAnswer == /\ input = "attached" /\ alive /\ Pending /\ log' = Append(log, "ans")
               /\ UNCHANGED <<alive, seat, watch, journal, fg, input, bad, outs, reqs, inputs, crashes>>
InputPrompt == /\ input = "attached" /\ alive /\ ~Pending
               /\ log' = Append(log, "prompt") /\ input' = "none" /\ fg' = "open"
               /\ bad' = (bad \/ fg # "settled")
               /\ UNCHANGED <<alive, seat, watch, journal, outs, reqs, inputs, crashes>>
InputElsewhere == /\ input # "none" /\ ~alive /\ fg = "settled" /\ input' = "none"
                  /\ UNCHANGED <<log, alive, seat, watch, journal, fg, bad, outs, reqs, inputs, crashes>>
Crash == /\ crashes < MaxCrash /\ crashes' = crashes + 1 /\ watch' = "off" /\ seat' = "none"
         /\ input' = IF input = "none" THEN "none" ELSE "waiting"
         /\ UNCHANGED <<log, alive, journal, fg, bad, outs, reqs, inputs>>

Next == Done \/ Out \/ Req \/ Idle \/ Exit \/ FgSettle \/ WatchStart \/ WatchFollow \/ WatchOpen
        \/ WatchAnswer \/ WatchSeal \/ InputArrive \/ InputCheck \/ InputAttach \/ InputAnswer
        \/ InputPrompt \/ InputElsewhere \/ Crash
Fair == /\ WF_vars(Done) /\ WF_vars(Retire) /\ WF_vars(FgSettle) /\ WF_vars(WatchStart)
        /\ WF_vars(WatchFollow) /\ WF_vars(WatchOpen) /\ WF_vars(WatchAnswer) /\ WF_vars(WatchSeal)
        /\ WF_vars(InputCheck) /\ WF_vars(InputAttach) /\ WF_vars(InputAnswer) /\ WF_vars(InputPrompt)
        /\ WF_vars(InputElsewhere) /\ WF_vars(InputArrive)
Spec == Init /\ [][Next]_vars /\ Fair

EveryFrameOwned == \A j \in journal : j.st = "sealed" =>
                      \A i \in 1..Now : (Auto(i) /\ Start(i) = j.from) => i < j.upto
OldForegroundBlocks == ~bad
OneAnswer == Count("ans", Now) <= Count("req", Now)
InputPrompts == (input = "waiting") ~> (input = "none")
RequestAnswered == Pending ~> (~Pending \/ ~alive)
MaxLen == 2 + 2*MaxOut + 2*MaxReq + 2*MaxInput + 2
JournalEnds == \A k \in 1..MaxLen :
   (k <= Now /\ k \in Starts) ~> (\E j \in journal : j.from = k /\ j.st = "sealed")
=============================================================================
