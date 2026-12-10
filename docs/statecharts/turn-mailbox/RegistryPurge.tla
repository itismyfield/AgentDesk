---------------------------- MODULE RegistryPurge ----------------------------
CONSTANT Atomic

VARIABLES registry, old, purge, input
vars == <<registry, old, purge, input>>

Init ==
    /\ registry = "old"
    /\ old = "idle"
    /\ purge = "none"
    /\ input = "new"

QueuePurge ==
    /\ purge = "none"
    /\ purge' = "queued"
    /\ UNCHANGED <<registry, old, input>>

Arrive ==
    /\ input = "new"
    /\ input' = "pending"
    /\ UNCHANGED <<registry, old, purge>>

DecidePurge ==
    /\ purge = "queued"
    /\ IF old = "idle"
          THEN /\ old' = "closed"
               /\ IF Atomic
                     THEN /\ registry' = "empty"
                          /\ purge' = "done"
                     ELSE /\ UNCHANGED registry
                          /\ purge' = "verdict"
          ELSE /\ purge' = "done"
               /\ UNCHANGED <<registry, old>>
    /\ UNCHANGED input

Unlink ==
    /\ purge = "verdict"
    /\ purge' = "done"
    /\ registry' = "empty"
    /\ UNCHANGED <<old, input>>

Admit ==
    /\ input = "pending"
    /\ (~Atomic \/ purge # "queued")
    /\ IF registry = "old"
          THEN /\ input' = IF old = "closed" THEN "refused" ELSE "old"
               /\ old' = IF old = "closed" THEN "closed" ELSE "busy"
               /\ UNCHANGED registry
          ELSE /\ input' = "successor"
               /\ registry' = "successor"
               /\ UNCHANGED old
    /\ UNCHANGED purge

Next == QueuePurge \/ Arrive \/ DecidePurge \/ Unlink \/ Admit

Spec == Init /\ [][Next]_vars /\ WF_vars(DecidePurge) /\ WF_vars(Admit)

RegistryExposesOnlyLiveActor == registry = "old" => old # "closed"
OldWorkRetainsRegistration == old = "busy" => registry = "old"
InputNeverRefused == input # "refused"
PendingEventuallyAccepted == input = "pending" ~> input \in {"old", "successor"}
=============================================================================
