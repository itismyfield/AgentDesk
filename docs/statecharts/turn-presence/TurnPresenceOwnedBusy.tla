---- MODULE TurnPresenceOwnedBusy ----
\* An owned front against self-started turns: they hold no mailbox token, and the idle gap
\* between two of them may close before the owner's readiness wait admits the front.
EXTENDS Naturals

CONSTANT BusyWake

VARIABLES pane, seen, woke, drive, front

vars == <<pane, seen, woke, drive, front>>

TypeOK ==
    /\ pane \in {"busy", "idle"}
    /\ seen \in {"busy", "idle"}
    /\ woke \in BOOLEAN
    /\ drive \in {"asleep", "woken"}
    /\ front \in {"held", "waiting", "joined"}

Init ==
    /\ pane = "idle"
    /\ seen = "idle"
    /\ woke = FALSE
    /\ drive = "asleep"
    /\ front = "waiting"

\* The pane starts a turn itself; a readiness wait it interrupts holds the front.
StartTurn ==
    /\ pane = "idle"
    /\ pane' = "busy"
    /\ front' = IF front = "waiting" THEN "held" ELSE front
    /\ UNCHANGED <<seen, woke, drive>>

\* A turn outlasts one presence tick; an idle gap need not.
EndTurn ==
    /\ pane = "busy"
    /\ seen = "busy"
    /\ pane' = "idle"
    /\ UNCHANGED <<seen, woke, drive, front>>

\* supervisor.rs apply: the idle transition wakes the owner; with BusyWake each busy spell wakes it
\* once too, and that pass reads Busy within the spell and pastes the front into the running turn.
Observe ==
    LET moved == pane # seen
        busy == BusyWake /\ pane = "busy" /\ front = "held" /\ (moved \/ ~woke)
    IN /\ seen' = pane
       /\ woke' = (pane = "busy" /\ ((~moved /\ woke) \/ busy))
       /\ front' = IF busy THEN "joined" ELSE front
       /\ drive' = IF pane = "idle" /\ moved /\ front = "held" THEN "woken" ELSE drive
       /\ UNCHANGED pane

\* The owner drive's pass: a busy pane takes the front mid-turn, an idle one waits for readiness.
Pass ==
    /\ drive = "woken"
    /\ drive' = "asleep"
    /\ front' = CASE front # "held" -> front
                  [] pane = "busy" -> "joined"
                  [] OTHER -> "waiting"
    /\ UNCHANGED <<pane, seen, woke>>

Ready ==
    /\ front = "waiting"
    /\ pane = "idle"
    /\ front' = "joined"
    /\ UNCHANGED <<pane, seen, woke, drive>>

Next == StartTurn \/ EndTurn \/ Observe \/ Pass \/ Ready

Spec ==
    /\ Init
    /\ [][Next]_vars
    /\ WF_vars(EndTurn)
    /\ WF_vars(Observe)
    /\ WF_vars(Pass)
    /\ WF_vars(Ready)

FrontJoins == <>(front = "joined")
====
