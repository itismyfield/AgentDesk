------------------------- MODULE QueueHoldRelease -------------------------
EXTENDS Naturals

CONSTANT Wired
VARIABLES kind, front, evidence, link, dirty, kicks, started

vars == <<kind, front, evidence, link, dirty, kicks, started>>
Sources == {"route", "pending", "replay", "hosted", "server", "cancel", "terminal"}
Required ==
    CASE kind = "route"    -> {"committed terminal"}
      [] kind = "pending"  -> {"preclaim expired"}
      [] kind = "replay"   -> {"database ready"}
      [] kind = "hosted"   -> {"watcher left", "gate open"}
      [] kind = "server"   -> {"ready after first failure", "owner revalidated"}
      [] kind = "cancel"   -> {"matching row absent", "anchor released"}
      [] kind = "terminal" -> {"mailbox released", "projection settled"}
Open == evidence = Required

Init ==
    /\ kind \in Sources
    /\ front \in {"queue", "dispatch marker"}
    /\ evidence = {}
    /\ link = "connected"
    /\ dirty = FALSE
    /\ kicks = 0
    /\ started = FALSE

Restore ==
    /\ front = "dispatch marker"
    /\ front' = "queue"
    /\ dirty' = Wired
    /\ UNCHANGED <<kind, evidence, link, kicks, started>>

Release ==
    /\ ~Open
    /\ \E item \in Required \ evidence :
           evidence' = evidence \cup {item}
    /\ dirty' = (dirty \/ (Wired /\ front = "queue" /\ link # "disconnected"))
    /\ UNCHANGED <<kind, front, link, kicks, started>>

Disconnect ==
    /\ kind = "route"
    /\ link = "connected"
    /\ link' = "disconnected"
    /\ UNCHANGED <<kind, front, evidence, dirty, kicks, started>>

Reconnect ==
    /\ link = "disconnected"
    /\ link' = "reconnected"
    /\ dirty' = (dirty \/ (Wired /\ front = "queue"))
    /\ UNCHANGED <<kind, front, evidence, kicks, started>>

Reconcile ==
    /\ dirty
    /\ dirty' = FALSE
    /\ IF Open /\ front = "queue"
          THEN /\ front' = "scheduled"
               /\ kicks' = kicks + 1
          ELSE UNCHANGED <<front, kicks>>
    /\ UNCHANGED <<kind, evidence, link, started>>

Start ==
    /\ front = "scheduled"
    /\ front' = "consumed"
    /\ started' = TRUE
    /\ UNCHANGED <<kind, evidence, link, dirty, kicks>>

Next == Release \/ Restore \/ Disconnect \/ Reconnect \/ Reconcile \/ Start
        \/ (Open /\ UNCHANGED vars)
Spec == Init /\ [][Next]_vars
        /\ WF_vars(Restore) /\ WF_vars(Release) /\ WF_vars(Reconnect)
        /\ WF_vars(Reconcile) /\ WF_vars(Start)

Fenced == kicks > 0 => Open
UniqueKick == kicks <= 1
Preserved == (front = "consumed") = started
EventuallyStarted == <>started
=============================================================================
