----------------------- MODULE TurnPresenceBindingScope -----------------------
\* Which channels presence watches and reports as config bindings start and stop running.
EXTENDS Naturals

CONSTANT Fixed

VARIABLES keyRetired, providerRetired, confirmed, worker, unknown, beat
vars == <<keyRetired, providerRetired, confirmed, worker, unknown, beat>>

\* Before judged the slot key too; fixed judges only the provider the binding runs as.
Runs == ~providerRetired /\ (Fixed \/ ~keyRetired)
\* Before watched every confirmed channel; fixed also needs a running binding.
Supervised == confirmed /\ (~Fixed \/ Runs)
HealthUnknown == unknown /\ Supervised

Init ==
    /\ keyRetired \in BOOLEAN /\ providerRetired \in BOOLEAN
    /\ confirmed \in BOOLEAN /\ worker = FALSE /\ unknown = FALSE /\ beat = FALSE

\* A config reload or a server brought back changes the provider the binding names.
Reconfigure ==
    /\ providerRetired' \in BOOLEAN /\ beat' = FALSE
    /\ UNCHANGED <<keyRetired, confirmed, worker, unknown>>

Confirm ==
    /\ ~confirmed /\ confirmed' = TRUE /\ beat' = FALSE
    /\ UNCHANGED <<keyRetired, providerRetired, worker, unknown>>

Spawn ==
    /\ Supervised /\ ~worker /\ worker' = TRUE /\ beat' = FALSE
    /\ UNCHANGED <<keyRetired, providerRetired, confirmed, unknown>>

\* A binding that does not run resolves no session; a running one may hold Unknown for other causes.
Observe ==
    /\ worker /\ Supervised
    /\ unknown' \in IF Runs THEN BOOLEAN ELSE {TRUE}
    /\ beat' = FALSE
    /\ UNCHANGED <<keyRetired, providerRetired, confirmed, worker>>

\* Fixed: each worker loop checks supervision first, so a stopped channel's worker ends.
Leave ==
    /\ Fixed /\ worker /\ ~Supervised
    /\ worker' = FALSE /\ beat' = FALSE
    /\ UNCHANGED <<keyRetired, providerRetired, confirmed, unknown>>

\* The typing loop's periodic unknown_still_held log and Busy refresh.
Heartbeat ==
    /\ worker /\ unknown /\ (Fixed => Supervised)
    /\ beat' = TRUE
    /\ UNCHANGED <<keyRetired, providerRetired, confirmed, worker, unknown>>

Next == Reconfigure \/ Confirm \/ Spawn \/ Observe \/ Leave \/ Heartbeat
Spec == Init /\ [][Next]_vars /\ WF_vars(Observe) /\ WF_vars(Leave)

\* A binding whose provider still runs is never stopped by the key it is filed under.
ProviderDecidesRetirement == ~providerRetired => Runs
\* Health names only channels whose binding runs.
NoStoppedBindingInHealth == HealthUnknown => Runs
\* No worker logs or types for a channel whose binding stopped.
NoStoppedBindingHeartbeat == beat => Runs
\* A running confirmed binding stays watched.
RunningBindingWatched == (confirmed /\ Runs) => Supervised
================================================================================
