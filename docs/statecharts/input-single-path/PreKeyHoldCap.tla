---------------------------- MODULE PreKeyHoldCap ----------------------------
\* One original held before any key under the staged pre-key hold policy (#8459 S3). The clock
\* counts only abnormal wait (idle, readiness unproven); a live turn ends the episode. CapT = 10 min.
EXTENDS Naturals
CONSTANTS Cap, TurnStops, Revoke
CapT == 3
VARIABLES input, session, clock, run, told, grant, sends, awaitRead
vars == <<input, session, clock, run, told, grant, sends, awaitRead>>
Init == input = "queued" /\ session = "unproven" /\ clock = 0 /\ run = 0
        /\ told = "none" /\ grant = FALSE /\ sends = 0 /\ awaitRead = FALSE
Queued == input = "queued"
\* Abnormal wait: the stored hold's clock runs; `run` is the abnormal time of this episode.
Tick == /\ Queued /\ session = "unproven" /\ clock < CapT
        /\ clock' = clock + 1 /\ run' = IF run < CapT THEN run + 1 ELSE run
        /\ UNCHANGED <<input, session, told, grant, sends, awaitRead>>
\* Mutant only: time behind a live turn advances the clock.
TurnTick == /\ ~TurnStops /\ Queued /\ session = "turn" /\ clock < CapT /\ clock' = clock + 1
            /\ UNCHANGED <<input, session, run, told, grant, sends, awaitRead>>
\* An ActiveTurn read (start_clock, the held watch) ends the episode: its hold goes.
TurnStarts == /\ Queued /\ ~awaitRead /\ session = "unproven" /\ session' = "turn" /\ run' = 0
              /\ clock' = IF TurnStops THEN 0 ELSE clock
              /\ UNCHANGED <<input, told, grant, sends, awaitRead>>
\* With no hold, Unknown followed by Unknown or Gone opens a new episode from zero.
TurnEnds == /\ ~awaitRead /\ session = "turn" /\ session' \in {"unproven", "ready"}
            /\ UNCHANGED <<input, clock, run, told, grant, sends, awaitRead>>
Proven == /\ ~awaitRead /\ session = "unproven" /\ session' = "ready"
          /\ UNCHANGED <<input, clock, run, told, grant, sends, awaitRead>>
Grant == /\ Queued /\ ~grant /\ grant' = TRUE
         /\ UNCHANGED <<input, session, clock, run, told, sends, awaitRead>>
\* A reserve with the grant sends the key. Without revoke a stale grant still reaches it.
Deliver == /\ grant /\ ~awaitRead /\ session = "ready" /\ (Queued \/ (~Revoke /\ input = "retained"))
           /\ input' \in IF Queued THEN {"delivered", "write-uncertain"} ELSE {input}
           /\ sends' = sends + 1 /\ grant' = FALSE
           /\ UNCHANGED <<session, clock, run, told, awaitRead>>
\* retain_capped_front: retained unsent, the grant revoked.
\* The stored origin decides whether a person notice is owed or a failure receipt suffices.
CapRetain == /\ Cap /\ Queued /\ ~awaitRead /\ clock >= CapT /\ input' = "retained"
             /\ grant' = IF Revoke THEN FALSE ELSE grant
             /\ told' \in {"person_owed", "automatic_receipt"}
             /\ UNCHANGED <<session, clock, run, sends, awaitRead>>
Tell == /\ input = "retained" /\ told = "person_owed" /\ told' = "person_told"
        /\ UNCHANGED <<input, session, clock, run, grant, sends, awaitRead>>
\* A restart drops the grant and preserves the hold's age, including downtime. If the saved hold
\* is already at its cap, a turn may have started while down and the cap waits for the first read.
Restart == /\ Queued /\ grant' = FALSE
           /\ IF session = "turn" /\ ~awaitRead
                 THEN UNCHANGED <<clock, run>>
                 ELSE /\ clock' \in clock..CapT /\ run' = clock'
           /\ awaitRead' = (clock' = CapT)
           /\ session' \in IF awaitRead' /\ session = "unproven" THEN {session, "turn"} ELSE {session}
           /\ UNCHANGED <<input, told, sends>>
\* A confirmed active turn ends the episode. Other reads leave the saved age available to the cap.
FirstRead == /\ Queued /\ grant /\ awaitRead /\ awaitRead' = FALSE
             /\ IF session = "turn"
                   THEN /\ run' = 0 /\ clock' = IF TurnStops THEN 0 ELSE clock
                   ELSE UNCHANGED <<clock, run>>
             /\ UNCHANGED <<input, session, told, grant, sends>>
\* Mutants only: boot retains past the cap, or a tick takes OFF's 10 s due into ON's retain.
BootRetain == /\ Queued /\ awaitRead /\ input' = "retained" /\ grant' = FALSE
              /\ UNCHANGED <<session, clock, run, told, sends, awaitRead>>
SplitRetain == /\ Queued /\ ~awaitRead /\ clock >= 1 /\ input' = "retained" /\ grant' = FALSE
               /\ UNCHANGED <<session, clock, run, told, sends, awaitRead>>
Next == Tick \/ TurnTick \/ TurnStarts \/ TurnEnds \/ Proven \/ Grant \/ Deliver
        \/ CapRetain \/ Tell \/ Restart \/ FirstRead
Spec == Init /\ [][Next]_vars /\ WF_vars(Tick) /\ WF_vars(CapRetain) /\ WF_vars(Tell)
        /\ WF_vars(Grant) /\ SF_vars(FirstRead) /\ SF_vars(Deliver)
SpecBug == Init /\ [][Next \/ BootRetain \/ SplitRetain]_vars /\ WF_vars(Tick)
TypeOK == /\ input \in {"queued", "delivered", "retained", "write-uncertain"}
          /\ session \in {"unproven", "turn", "ready"} /\ clock \in 0..CapT /\ run \in 0..CapT
          /\ told \in {"none", "person_owed", "person_told", "automatic_receipt"}
          /\ awaitRead \in BOOLEAN
OneDelivery == sends <= 1
NoSendAfterRetain == ~(input = "retained" /\ sends > 0)
UncertainWasKeyed == input = "write-uncertain" => sends = 1
ClockCountsOnlyAbnormal == clock <= run
RetainOnlyAtCap == input = "retained" => run >= CapT
RetainNotInTurn == input = "retained" => session # "turn"
RetainAfterRead == input = "retained" => ~awaitRead
HeldFrontLeaves == (<>[](session = "unproven") /\ <>[][~Restart]_vars) => <>(input # "queued")
RetainedIsTold == (input = "retained") ~> (told \in {"person_told", "automatic_receipt"})
ReadyDelivers == (Queued /\ session = "ready") ~> (input # "queued")
=============================================================================
