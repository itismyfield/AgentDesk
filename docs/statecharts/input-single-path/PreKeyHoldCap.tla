---------------------------- MODULE PreKeyHoldCap ----------------------------
\* One original held before any key under the staged pre-key hold policy (#8459 S3). The clock
\* counts only abnormal wait (idle, readiness unproven); a live turn ends the episode. CapT = 10 min.
EXTENDS Naturals
CONSTANTS Cap, TurnStops, Revoke
CapT == 3
VARIABLES input, session, clock, run, told, grant, sends
vars == <<input, session, clock, run, told, grant, sends>>
Init == input = "queued" /\ session = "unproven" /\ clock = 0 /\ run = 0
        /\ told = 0 /\ grant = FALSE /\ sends = 0
Queued == input = "queued"
\* Abnormal wait: the stored hold's clock runs; `run` is the abnormal time of this episode.
Tick == /\ Queued /\ session = "unproven" /\ clock < CapT
        /\ clock' = clock + 1 /\ run' = IF run < CapT THEN run + 1 ELSE run
        /\ UNCHANGED <<input, session, told, grant, sends>>
\* Mutant only: time behind a live turn advances the clock.
TurnTick == /\ ~TurnStops /\ Queued /\ session = "turn" /\ clock < CapT /\ clock' = clock + 1
            /\ UNCHANGED <<input, session, run, told, grant, sends>>
\* An ActiveTurn read (start_clock, the held watch) ends the episode: its hold goes.
TurnStarts == /\ Queued /\ session = "unproven" /\ session' = "turn" /\ run' = 0
              /\ clock' = IF TurnStops THEN 0 ELSE clock
              /\ UNCHANGED <<input, told, grant, sends>>
\* The turn ends: an Unknown read with no hold opens a new episode from zero.
TurnEnds == /\ session = "turn" /\ session' \in {"unproven", "ready"}
            /\ UNCHANGED <<input, clock, run, told, grant, sends>>
Proven == /\ session = "unproven" /\ session' = "ready"
          /\ UNCHANGED <<input, clock, run, told, grant, sends>>
Grant == /\ Queued /\ ~grant /\ grant' = TRUE
         /\ UNCHANGED <<input, session, clock, run, told, sends>>
\* A reserve with the grant sends the key. Without revoke a stale grant still reaches it.
Deliver == /\ grant /\ session = "ready" /\ (Queued \/ (~Revoke /\ input = "retained"))
           /\ input' = IF Queued THEN "delivered" ELSE input
           /\ sends' = sends + 1 /\ grant' = FALSE /\ UNCHANGED <<session, clock, run, told>>
\* retain_capped_front: retained unsent, one notice owed, the grant revoked.
CapRetain == /\ Cap /\ Queued /\ clock >= CapT /\ input' = "retained"
             /\ grant' = IF Revoke THEN FALSE ELSE grant
             /\ UNCHANGED <<session, clock, run, told, sends>>
Tell == /\ input = "retained" /\ told = 0 /\ told' = 1
        /\ UNCHANGED <<input, session, clock, run, grant, sends>>
\* A restart drops the grant; the hold keeps its start. Down time no read saw may pass the cap
\* behind a turn: boot ends that episode (boot_tick), so the drive's first read restarts it.
Restart == /\ Queued /\ grant' = FALSE
           /\ session' \in {session, IF session = "unproven" THEN "turn" ELSE session}
           /\ \E c \in clock..CapT : clock' = (IF c = CapT THEN 0 ELSE c) /\ run' = clock'
           /\ UNCHANGED <<input, told, sends>>
\* Mutants only: boot retains past the cap, or a tick takes OFF's 10 s due into ON's retain.
BootRetain == /\ Queued /\ session' = "turn" /\ clock' = CapT /\ run' = CapT
              /\ UNCHANGED <<input, told, grant, sends>>
SplitRetain == /\ Queued /\ clock >= 1 /\ input' = "retained" /\ grant' = FALSE
               /\ UNCHANGED <<session, clock, run, told, sends>>
Next == Tick \/ TurnTick \/ TurnStarts \/ TurnEnds \/ Proven \/ Grant \/ Deliver
        \/ CapRetain \/ Tell \/ Restart
Spec == Init /\ [][Next]_vars /\ WF_vars(Tick) /\ WF_vars(CapRetain) /\ WF_vars(Tell)
        /\ WF_vars(Grant) /\ SF_vars(Deliver)
SpecBug == Init /\ [][Next \/ BootRetain \/ SplitRetain]_vars /\ WF_vars(Tick)
TypeOK == /\ input \in {"queued", "delivered", "retained"}
          /\ session \in {"unproven", "turn", "ready"} /\ clock \in 0..CapT /\ run \in 0..CapT
OneDelivery == sends <= 1
NoSendAfterRetain == ~(input = "retained" /\ sends > 0)
ClockCountsOnlyAbnormal == clock <= run
RetainOnlyAtCap == input = "retained" => run >= CapT
RetainNotInTurn == input = "retained" => session # "turn"
HeldFrontLeaves == (<>[](session = "unproven") /\ <>[][~Restart]_vars) => <>(input # "queued")
RetainedIsTold == (input = "retained") ~> (told = 1)
ReadyDelivers == (Queued /\ session = "ready") ~> (input # "queued")
=============================================================================
