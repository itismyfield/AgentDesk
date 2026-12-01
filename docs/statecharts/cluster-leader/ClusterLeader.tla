--------------------------- MODULE ClusterLeader ---------------------------
EXTENDS Naturals, FiniteSets

CONSTANT Variant
Nodes == {"A", "B", "P"}
Others == Nodes \ {"P"}
Free == "free"
ReturnedBy == [A |-> "returnedByA", B |-> "returnedByB"]

VARIABLES holder, active, unit, up, boot, row, delta, samples, phase
vars == <<holder, active, unit, up, boot, row, delta, samples, phase>>
seat == <<holder, active, samples, phase>>
peer == <<up, boot, row, delta>>

\* At most one outstanding unit per node. A timed-out hook outlives its
\* caller. Only the particular unit interrupted by force is exempt.
Work(n) == IF unit[n] \in {"work", "lostWork"} THEN 1 ELSE 0
Hook(n) == unit[n] \in {"hook", "lostHook"}
Busy(n) == Work(n) > 0 \/ Hook(n)
Interrupted(n) == unit[n] \in {"lostWork", "lostHook"}
Waiting == row.fresh /\ row.waiting

Init ==
    /\ holder = Free /\ active = {} /\ phase = "lead" /\ samples = 0
    /\ unit = [n \in Nodes |-> "idle"]
    /\ up = TRUE /\ boot = 1
    /\ row = [boot |-> 1, waiting |-> FALSE, fresh |-> FALSE]
    /\ delta = 3

Take(n) ==
    /\ holder = Free
    /\ holder' = n /\ active' = {n} /\ samples' = 0 /\ phase' = "lead"
    /\ UNCHANGED unit

AcquirePreferred ==
    /\ up /\ Take("P")
    /\ row' = [boot |-> boot, waiting |-> FALSE, fresh |-> TRUE]
    /\ delta' = 3 /\ UNCHANGED <<up, boot>>

AcquireStandby ==
    /\ (~Waiting \/ Variant \in {"Before", "NoDefer"})
    /\ \E n \in Others : Take(n)
    /\ UNCHANGED peer

\* A failed lookup on either acquisition path falls through to pg_try.
PeerReadErrorTake ==
    /\ Waiting /\ Variant \notin {"Before", "NoDefer"}
    /\ \E n \in Others : Take(n)
    /\ UNCHANGED peer

Defer == holder = Free /\ Waiting /\ Variant \notin {"Before", "NoDefer"}
         /\ UNCHANGED vars

\* Relative heartbeat generation since the acting holder's last sample.
\* 0 is a reread, 1..2 advanced within two intervals, 3 is unpaired/late.
\* Saturation never turns a new timestamp into a duplicate.
Publish ==
    /\ up /\ holder # Free
    /\ row' = [boot |-> boot, waiting |-> holder # "P" /\ Variant # "Before",
               fresh |-> TRUE]
    /\ delta' = IF boot # row.boot \/ ~row.fresh \/ delta >= 2 THEN 3 ELSE delta + 1
    /\ UNCHANGED <<up, boot, seat, unit>>

\* P's dedicated connection failed. Its heartbeat can still clear waiting.
AcquisitionError ==
    /\ up /\ holder # "P"
    /\ row' = [boot |-> boot, waiting |-> FALSE, fresh |-> TRUE]
    /\ delta' = 3 /\ UNCHANGED <<up, boot, seat, unit>>

StopPreferred ==
    /\ up /\ up' = FALSE
    /\ unit' = [unit EXCEPT !["P"] = "idle"]
    /\ IF holder = "P"
          THEN /\ holder' = Free /\ active' = {} /\ samples' = 0 /\ phase' = "lead"
          ELSE UNCHANGED seat
    /\ UNCHANGED <<boot, row, delta>>

RestartPreferred ==
    /\ ~up /\ boot = 1 /\ up' = TRUE /\ boot' = 2
    /\ UNCHANGED <<seat, unit, row, delta>>

AgeRow ==
    /\ row.fresh /\ row' = [row EXCEPT !.fresh = FALSE]
    /\ delta' = 3 /\ UNCHANGED <<up, boot, seat, unit>>

ExpireWaiting == ~up /\ AgeRow
MissedHeartbeats == up /\ AgeRow

ForceLoss ==
    /\ holder \in Nodes
    /\ unit' = [unit EXCEPT ![holder] = CASE @ = "work" -> "lostWork"
                                           [] @ = "hook" -> "lostHook"
                                           [] OTHER -> @]
    /\ holder' = Free /\ active' = {} /\ samples' = 0 /\ phase' = "lost"
    /\ UNCHANGED peer

Inspect == holder \in Others /\ phase = "lead" /\ Waiting /\ Variant # "Before"
Threshold == IF Variant = "OneBeat" THEN 1 ELSE 2
Count == IF samples = 0 \/ delta = 3 THEN 1 ELSE 2
NewSample == Inspect /\ (samples = 0 \/ delta # 0)

RecordSample ==
    /\ NewSample /\ Count < Threshold /\ samples' = Count /\ delta' = 0
    /\ UNCHANGED <<holder, active, phase, unit, up, boot, row>>

Reread == Inspect /\ samples = 1 /\ delta = 0 /\ UNCHANGED vars

StartDrain ==
    /\ NewSample /\ Count >= Threshold /\ samples' = Count /\ delta' = 0
    /\ phase' = "drain" /\ active' = {}
    /\ UNCHANGED <<holder, unit, up, boot, row>>

\* Failed SELECT, absent/offline/nonwaiting or stale row invalidates evidence.
ResetSample ==
    /\ holder \in Others /\ phase = "lead" /\ samples # 0
    /\ samples' = 0 /\ delta' = 3
    /\ UNCHANGED <<holder, active, phase, unit, up, boot, row>>

Resume(p) ==
    /\ phase = "drain" /\ active' = {holder} /\ phase' = p /\ samples' = 0
    /\ delta' = 3 /\ UNCHANGED <<holder, unit, up, boot, row>>

CancelDrain == ~Waiting /\ Resume("lead")
ReadErrorInDrain == Waiting /\ Resume("lead")
Deadline == phase = "drain" /\ Busy(holder) /\ Resume("cooldown")
CooldownEnds == phase = "cooldown" /\ phase' = "lead"
                /\ UNCHANGED <<holder, active, samples, peer, unit>>

StartWork ==
    /\ \E n \in active : unit[n] = "idle" /\ unit' = [unit EXCEPT ![n] = "work"]
    /\ UNCHANGED <<seat, peer>>

HookTimeout ==
    /\ \E n \in Nodes : unit[n] = "work" /\ unit' = [unit EXCEPT ![n] = "hook"]
    /\ UNCHANGED <<seat, peer>>

Finish(n) ==
    /\ Busy(n) /\ unit' = [unit EXCEPT ![n] = "idle"]
    /\ UNCHANGED <<seat, peer>>

Unlock ==
    /\ phase = "drain" /\ Waiting
    /\ (Variant = "NoDrain" \/ Work(holder) = 0)
    /\ (Variant = "HookLeak" \/ ~Hook(holder))
    /\ holder' = Free /\ active' = {} /\ phase' = ReturnedBy[holder] /\ samples' = 0
    /\ UNCHANGED <<peer, unit>>

Next == AcquirePreferred \/ AcquireStandby \/ PeerReadErrorTake \/ Defer \/ Publish \/ AcquisitionError
        \/ StopPreferred \/ RestartPreferred \/ ExpireWaiting \/ MissedHeartbeats \/ ForceLoss
        \/ RecordSample \/ Reread \/ StartDrain \/ ResetSample
        \/ CancelDrain \/ ReadErrorInDrain \/ Deadline \/ CooldownEnds
        \/ StartWork \/ HookTimeout \/ (\E n \in Nodes : Finish(n)) \/ Unlock

TypeOK ==
    /\ holder \in Nodes \cup {Free} /\ active \subseteq Nodes
    /\ unit \in [Nodes -> {"idle","work","hook","lostWork","lostHook"}]
    /\ up \in BOOLEAN /\ boot \in 1..2
    /\ row \in [boot : 1..2, waiting : BOOLEAN, fresh : BOOLEAN]
    /\ delta \in 0..3 /\ samples \in 0..2 /\ phase \in {"lead","drain","cooldown","lost"} \cup {ReturnedBy[n] : n \in Others}

UninterruptedWork == {n \in Nodes : Busy(n) /\ ~Interrupted(n)}
NoWorkOverlap == Cardinality(UninterruptedWork) <= 1
\* The release witness identifies the old holder even when the lock is free.
\* A planned unlock must also wait for an interrupted unit still on that node.
UnlockAfterWork == \A n \in Others : phase = ReturnedBy[n] => ~Busy(n)
TwoBeatsBeforeDrain == phase = "drain" => samples = 2

\* Fair ticks/readers, including sampling a timely advancement when that
\* opportunity recurs. A contender gets no fairness on intermittently free locks.
Observe == RecordSample \/ Reread \/ StartDrain
TimelyRead == delta \in 1..2 /\ Observe
Spec == Init /\ [][Next]_vars
        /\ WF_vars(AcquirePreferred) /\ WF_vars(AcquireStandby) /\ WF_vars(Publish)
        /\ WF_vars(Observe) /\ SF_vars(TimelyRead) /\ WF_vars(Unlock)
        /\ WF_vars(ExpireWaiting) /\ WF_vars(CancelDrain) /\ WF_vars(CooldownEnds)
        /\ (\A n \in Nodes : WF_vars(Finish(n)))

\* Eventually PG and peer reads succeed and units fit the drain deadline.
ReadFailure == (Waiting /\ ResetSample) \/ ReadErrorInDrain
Disturbance == ForceLoss \/ AcquisitionError \/ ReadFailure \/ PeerReadErrorTake \/ MissedHeartbeats \/ Deadline
PreferredReturns == (<>[]up /\ <>[][~Disturbance]_vars) => <>[](holder = "P")
StoppedFailsOver == (<>[](~up) /\ <>[][~ForceLoss]_vars) => <>[](holder \in Others)

\* Operator's one-restart drill, only for rendering the chart. All arrows
\* are Next steps. The six checked configurations use unrestricted Spec.
RestartDrill ==
    \/ (boot = 1 /\ up /\ AcquirePreferred)
    \/ (boot = 1 /\ holder = "P" /\ StopPreferred)
    \/ (~up /\ AcquireStandby /\ holder' = "A")
    \/ (~up /\ holder = "A" /\ StartWork)
    \/ (~up /\ Work("A") = 1 /\ RestartPreferred)
    \/ (boot = 2 /\ holder = "A" /\ Publish)
    \/ RecordSample \/ Reread \/ StartDrain
    \/ (phase = "drain" /\ (HookTimeout \/ Finish("A")))
    \/ Unlock
    \/ (boot = 2 /\ (Defer \/ AcquirePreferred))
    \/ (boot = 2 /\ holder = "P" /\ Publish)

=============================================================================
