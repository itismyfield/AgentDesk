----------------------- MODULE TurnPresenceBindingScope -----------------------
\* Which channels presence watches and reports as config bindings start and stop running.
EXTENDS Naturals

CONSTANT Fixed

VARIABLES keyRetired, providerRetired, confirmed, unknown, noticed
vars == <<keyRetired, providerRetired, confirmed, unknown, noticed>>

\* Before judged the slot key too; fixed judges only the provider the binding runs as.
Runs == ~providerRetired /\ (Fixed \/ ~keyRetired)
\* Before watched every confirmed channel; fixed also needs a running binding.
Supervised == confirmed /\ (~Fixed \/ Runs)
HealthUnknown == unknown /\ Supervised

Init ==
    /\ keyRetired \in BOOLEAN /\ providerRetired \in BOOLEAN
    /\ confirmed \in BOOLEAN /\ unknown = FALSE /\ noticed = FALSE

\* A config reload or a server brought back changes the provider the binding names.
Reconfigure ==
    /\ providerRetired' \in BOOLEAN
    /\ UNCHANGED <<keyRetired, confirmed, unknown, noticed>>

Confirm ==
    /\ ~confirmed /\ confirmed' = TRUE
    /\ UNCHANGED <<keyRetired, providerRetired, unknown, noticed>>

\* A tick reads only supervised channels; a binding that does not run resolves no session.
Observe ==
    /\ Supervised
    /\ unknown' = ~Runs
    /\ noticed' = (noticed \/ ~Runs)
    /\ UNCHANGED <<keyRetired, providerRetired, confirmed>>

Next == Reconfigure \/ Confirm \/ Observe
Spec == Init /\ [][Next]_vars /\ WF_vars(Observe)

\* A binding whose provider still runs is never stopped by the key it is filed under.
ProviderDecidesRetirement == ~providerRetired => Runs
\* Health and notices name only channels whose binding runs.
NoStoppedBindingInHealth == HealthUnknown => Runs
NoStoppedBindingNotice == (noticed /\ Supervised) => Runs
\* A running confirmed binding stays watched.
RunningBindingWatched == (confirmed /\ Runs) => Supervised
================================================================================
