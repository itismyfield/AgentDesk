---- MODULE TurnPresenceUnboundWake ----
EXTENDS Naturals

VARIABLES remote, visible, notified, reconnected, gen, seen,
          reading, sampled, snapshot, elapsed, lag

vars == <<remote, visible, notified, reconnected, gen, seen,
          reading, sampled, snapshot, elapsed, lag>>

Init ==
    /\ remote = FALSE /\ visible = FALSE
    /\ notified = FALSE /\ reconnected = FALSE
    /\ gen = 0 /\ seen = 0
    /\ reading = FALSE /\ sampled = 0 /\ snapshot = FALSE
    /\ elapsed = 0 /\ lag = 0

Commit ==
    /\ ~remote
    /\ remote' = TRUE
    /\ notified' \in BOOLEAN
    /\ gen' = gen + (IF notified' THEN 1 ELSE 0)
    /\ UNCHANGED <<visible, reconnected, seen, reading, sampled, snapshot, elapsed, lag>>

Reconnect ==
    /\ ~reconnected
    /\ reconnected' = TRUE
    /\ gen' = gen + 1
    /\ UNCHANGED <<remote, visible, notified, seen, reading, sampled, snapshot, elapsed, lag>>

Due == gen # seen \/ elapsed = 60

Tick ==
    /\ ~reading /\ ~Due
    /\ elapsed' = elapsed + 3
    /\ lag' = IF remote /\ ~visible THEN lag + 3 ELSE 0
    /\ UNCHANGED <<remote, visible, notified, reconnected, gen, seen, reading, sampled, snapshot>>

BeginRead ==
    /\ ~reading /\ Due
    /\ reading' = TRUE
    /\ sampled' = gen
    /\ snapshot' = remote
    /\ UNCHANGED <<remote, visible, notified, reconnected, gen, seen, elapsed, lag>>

FinishRead ==
    /\ reading
    /\ reading' = FALSE
    /\ visible' = snapshot
    /\ seen' = sampled
    /\ elapsed' = 0
    /\ UNCHANGED <<remote, notified, reconnected, gen, sampled, snapshot, lag>>

Next == Commit \/ Reconnect \/ Tick \/ BeginRead \/ FinishRead

Spec == Init /\ [][Next]_vars /\ WF_vars(Tick) /\ WF_vars(BeginRead) /\ WF_vars(FinishRead)

WithinFallback == lag <= 60
NoEarlyRead == reading => Due
NoLostWake == (notified /\ ~visible) => gen # seen
RemoteEventuallyVisible == remote ~> visible
====
