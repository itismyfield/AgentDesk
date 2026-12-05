-------------------------- MODULE WatcherReacquire --------------------------
VARIABLE r
vars == <<r>>
Active == {"Generating", "Tool"}
Foreground == Active \cup {"Submitted", "Idle", "Unknown"}
Init ==
    \E foreground \in Foreground, pane \in BOOLEAN, overlaps \in BOOLEAN:
        r = [foreground |-> foreground, pane |-> pane, overlaps |-> overlaps,
             source |-> 0, turn |-> 0, expired |-> FALSE,
             sampledSource |-> 0, sampledTurn |-> 0, sampledActive |-> FALSE,
             phase |-> "read", lease |-> "none", row |-> "absent", intakeWritten |-> FALSE, bad |-> FALSE]

\* The watcher opened source 0. A later turn moves its floor past the read end.
CurrentProof ==
    /\ r.source = 0 /\ r.turn = 0 /\ r.overlaps
    /\ r.foreground \in Active /\ ~r.expired
Observe ==
    /\ r.phase = "read"
    /\ r' = [r EXCEPT !.phase = "observed", !.sampledSource = r.source,
                       !.sampledTurn = r.turn, !.sampledActive = CurrentProof]
SameObservation ==
    r.sampledActive /\ CurrentProof /\ r.sampledSource = r.source /\ r.sampledTurn = r.turn

\* Select PaneGate for the pre-fix production behavior.
PaneGate == r.pane
TranscriptGate == SameObservation
Gate == TranscriptGate

ReplaceSource ==
    /\ r.source = 0
    /\ r' = [r EXCEPT !.source = 1]
NextTurn ==
    /\ r.turn = 0
    /\ r' = [r EXCEPT !.turn = 1, !.foreground = "Generating", !.expired = FALSE]
Expire ==
    /\ r.foreground \in Active /\ ~r.expired
    /\ r' = [r EXCEPT !.expired = TRUE]
EndTurn ==
    /\ r.foreground \in Active
    /\ r' = [r EXCEPT !.foreground = "Idle"]

IntakeLease ==
    /\ r.lease = "none" /\ r.row = "absent"
    /\ r' = [r EXCEPT !.lease = "intake"]
\* The row's sidecar orders publication even if a publisher holds no channel lease.
IntakeCAS ==
    /\ r.row = "absent"
    /\ r' = [r EXCEPT !.row = "intake", !.intakeWritten = TRUE,
                       !.lease = IF r.lease = "intake" THEN "none" ELSE r.lease]
TransitionLease ==
    /\ r.phase = "observed" /\ r.lease = "none" /\ r.row = "absent" /\ Gate
    /\ r' = [r EXCEPT !.phase = "leased", !.lease = "watcher"]
ReacquireCAS ==
    /\ r.phase = "leased" /\ r.lease = "watcher"
    /\ LET save == r.row = "absent" /\ Gate IN
        r' = [r EXCEPT !.phase = "done", !.lease = "none",
                       !.row = IF save THEN "watcher" ELSE r.row,
                       !.bad = r.bad \/ (save /\ ~SameObservation)]

Next == Observe \/ ReplaceSource \/ NextTurn \/ Expire \/ EndTurn \/
        IntakeLease \/ IntakeCAS \/ TransitionLease \/ ReacquireCAS
Spec == Init /\ [][Next]_vars /\ WF_vars(Observe) /\
        WF_vars(TransitionLease) /\ WF_vars(ReacquireCAS)
NoUnprovenReacquire == ~r.bad
IntakeRetainsOwnership == r.intakeWritten => r.row = "intake"
StableActiveReacquires ==
    (<>[](CurrentProof /\ r.row # "intake" /\ r.lease # "intake")) => <>(r.row = "watcher")
=============================================================================
