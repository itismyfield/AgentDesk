-------------------------- MODULE WatcherReacquire --------------------------
VARIABLE r
vars == <<r>>

Active == {"Generating", "Tool"}
Init ==
    \E foreground \in Active \cup {"Submitted", "Idle", "Unknown"},
       overlaps \in BOOLEAN, pane \in BOOLEAN:
        r = [foreground |-> foreground, overlaps |-> overlaps, pane |-> pane,
             source |-> "original", expired |-> FALSE, observed |-> FALSE,
             phase |-> "read", lease |-> "free", owner |-> "absent",
             intakePublished |-> FALSE, unprovenWrite |-> FALSE]

\* The same opened source and active turn must still cover part of the read.
CurrentProof ==
    /\ r.foreground \in Active /\ ~r.expired
    /\ r.source = "original" /\ r.overlaps
Observe ==
    /\ r.phase = "read"
    /\ r' = [r EXCEPT !.phase = "observed", !.observed = CurrentProof]

\* Set Gate to PaneGate to replay the old policy with the same invariants.
PaneGate == r.pane
TranscriptGate == r.observed /\ CurrentProof
Gate == TranscriptGate

ReplaceSource ==
    /\ r.source = "original"
    /\ r' = [r EXCEPT !.source = "replaced"]
SupersedeRead ==
    /\ r.overlaps
    /\ r' = [r EXCEPT !.overlaps = FALSE]
Expire ==
    /\ r.foreground \in Active /\ ~r.expired
    /\ r' = [r EXCEPT !.expired = TRUE]
EndTurn ==
    /\ r.foreground \in Active
    /\ r' = [r EXCEPT !.foreground = "Idle"]

IntakeLease ==
    /\ r.lease = "free" /\ r.owner = "absent"
    /\ r' = [r EXCEPT !.lease = "intake"]
IntakeCAS ==
    /\ r.owner = "absent"
    /\ r' = [r EXCEPT !.owner = "intake", !.intakePublished = TRUE,
                       !.lease = IF r.lease = "intake" THEN "free" ELSE r.lease]
RecoveryLease ==
    /\ r.phase = "observed" /\ r.lease = "free" /\ r.owner = "absent" /\ Gate
    /\ r' = [r EXCEPT !.phase = "leased", !.lease = "watcher"]
RecoveryCAS ==
    /\ r.phase = "leased" /\ r.lease = "watcher"
    /\ LET publish == r.owner = "absent" /\ Gate IN
        r' = [r EXCEPT !.phase = "done", !.lease = "free",
                       !.owner = IF publish THEN "watcher" ELSE r.owner,
                       !.unprovenWrite = publish /\ ~TranscriptGate]

Next == Observe \/ ReplaceSource \/ SupersedeRead \/ Expire \/ EndTurn \/
        IntakeLease \/ IntakeCAS \/ RecoveryLease \/ RecoveryCAS
Spec == Init /\ [][Next]_vars /\ WF_vars(Observe) /\
        WF_vars(RecoveryLease) /\ WF_vars(RecoveryCAS)

NoUnprovenReacquire == ~r.unprovenWrite
IntakeRetainsOwnership == r.intakePublished => r.owner = "intake"
StableActiveReacquires ==
    (<>[](CurrentProof /\ r.owner # "intake" /\ r.lease # "intake")) => <>(r.owner = "watcher")
=============================================================================
