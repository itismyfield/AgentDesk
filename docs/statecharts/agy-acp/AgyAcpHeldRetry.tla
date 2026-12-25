--------------------------- MODULE AgyAcpHeldRetry ---------------------------
CONSTANT UtilityPeriodicRecovery
VARIABLES utility, delivery, catchUpRan

vars == <<utility, delivery, catchUpRan>>

Init ==
    /\ utility \in BOOLEAN
    /\ delivery = "Held"
    /\ catchUpRan = FALSE

PeriodicRecovery ==
    /\ delivery = "Held"
    /\ (~utility \/ UtilityPeriodicRecovery)
    /\ delivery' = "Retry"
    /\ catchUpRan' = ~utility
    /\ UNCHANGED utility

RetryResult ==
    /\ delivery = "Retry"
    /\ delivery' \in {"Held", "Confirmed"}
    /\ UNCHANGED <<utility, catchUpRan>>

Spec ==
    /\ Init
    /\ [][PeriodicRecovery \/ RetryResult]_vars
    /\ WF_vars(PeriodicRecovery)
    /\ WF_vars(RetryResult)

HeldEventuallyRetried == (delivery = "Held") ~> (delivery = "Retry")
UtilityNeverCatchesUp == utility => ~catchUpRan
==============================================================================
