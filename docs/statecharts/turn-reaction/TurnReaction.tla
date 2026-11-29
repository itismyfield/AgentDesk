---------------------------- MODULE TurnReaction ----------------------------
\* Input-message completion reaction on a Claude TUI O channel: two serial turns.
\* Owner "current": watcher Path B only (the bridge's own O mark never fires).
\* Owner "presence_last": presence idle completes the most recently started anchor.
\* Owner "presence_all": presence idle completes every anchor whose O turn end is posted.
\* Owner "writer_end": the O writer's turn-end post completes its own anchor.
EXTENDS Naturals
CONSTANT Owner, PathBInO, BridgeMarks, Guarded
T == {1, 2}
VARIABLES st, kind, row, watcher, oEnd, view, live, adds, pb
vars == <<st, kind, row, watcher, oEnd, view, live, adds, pb>>

Init == /\ st = [t \in T |-> "wait"]
        /\ kind \in [T -> {"user", "cont"}]
        /\ row = [t \in T |-> FALSE]
        /\ watcher = FALSE
        /\ oEnd = [t \in T |-> FALSE]
        /\ view = [t \in T |-> "none"]
        /\ live = [t \in T |-> FALSE]
        /\ adds = [t \in T |-> 0]
        /\ pb = [t \in T |-> FALSE]

\* The reconciler: pending -> done; done while live is a no-op; otherwise a cold terminal
\* clears every reaction and adds done again. Guarded completes only a pending target.
Complete(t) ==
    IF view[t] = "pending"
    THEN /\ view' = [view EXCEPT ![t] = "done"] /\ live' = [live EXCEPT ![t] = TRUE]
         /\ adds' = [adds EXCEPT ![t] = @ + 1]
    ELSE IF Guarded \/ (view[t] = "done" /\ live[t])
         THEN UNCHANGED <<view, live, adds>>
         ELSE /\ view' = [view EXCEPT ![t] = "done"] /\ live' = [live EXCEPT ![t] = TRUE]
              /\ adds' = [adds EXCEPT ![t] = IF @ < 2 THEN @ + 1 ELSE 2]

\* Mailbox serial start; a user input gets its hourglass, a continuation note none.
Start(t) == /\ st[t] = "wait" /\ (t = 1 \/ st[1] = "final")
            /\ st' = [st EXCEPT ![t] = "run"] /\ row' = [row EXCEPT ![t] = TRUE]
            /\ view' = [view EXCEPT ![t] = IF kind[t] = "user" THEN "pending" ELSE "none"]
            /\ live' = [live EXCEPT ![t] = kind[t] = "user"]
            /\ UNCHANGED <<kind, watcher, oEnd, adds, pb>>
EndTui(t) == /\ st[t] = "run" /\ st' = [st EXCEPT ![t] = "ended"]
             /\ UNCHANGED <<kind, row, watcher, oEnd, view, live, adds, pb>>
\* The watcher may attach late or never; no fairness.
Attach == /\ ~watcher /\ watcher' = TRUE
          /\ UNCHANGED <<st, kind, row, oEnd, view, live, adds, pb>>
\* Path B reads the live row of a committed turn and skips relay-ownership-only rows.
PathB(t) == /\ Owner = "current" \/ PathBInO
            /\ watcher /\ row[t] /\ st[t] = "ended" /\ kind[t] = "user" /\ ~pb[t]
            /\ pb' = [pb EXCEPT ![t] = TRUE] /\ Complete(t)
            /\ UNCHANGED <<st, kind, row, watcher, oEnd>>
\* The bridge clears the row; it marks first only when BridgeMarks.
Finalize(t) == /\ st[t] = "ended"
               /\ st' = [st EXCEPT ![t] = "final"] /\ row' = [row EXCEPT ![t] = FALSE]
               /\ IF BridgeMarks /\ kind[t] = "user" THEN Complete(t)
                  ELSE UNCHANGED <<view, live, adds>>
               /\ UNCHANGED <<kind, watcher, oEnd, pb>>
\* The O writer posts the anchor's answer and turn end after the native turn ends.
WriterEnd(t) == /\ st[t] \in {"ended", "final"} /\ ~oEnd[t]
                /\ oEnd' = [oEnd EXCEPT ![t] = TRUE]
                /\ IF Owner = "writer_end" /\ kind[t] = "user" THEN Complete(t)
                   ELSE UNCHANGED <<view, live, adds>>
                /\ UNCHANGED <<st, kind, row, watcher, pb>>
\* A level-polled idle reading: seen only while no turn runs or is unfinished.
Idle == \A t \in T : st[t] \in {"wait", "final"}
LastStarted == IF st[2] # "wait" THEN 2 ELSE 1
PresenceIdle(t) ==
    /\ Idle
    /\ \/ Owner = "presence_all" /\ oEnd[t] /\ kind[t] = "user"
       \/ Owner = "presence_last" /\ t = LastStarted /\ oEnd[t] /\ kind[t] = "user"
    /\ Complete(t)
    /\ UNCHANGED <<st, kind, row, watcher, oEnd, pb>>
Evict(t) == /\ view[t] = "done" /\ live[t] /\ live' = [live EXCEPT ![t] = FALSE]
            /\ UNCHANGED <<st, kind, row, watcher, oEnd, view, adds, pb>>

Next == \/ Attach
        \/ \E t \in T : Start(t) \/ EndTui(t) \/ PathB(t) \/ Finalize(t) \/ WriterEnd(t)
                        \/ PresenceIdle(t) \/ Evict(t)
Fair == \A t \in T : /\ WF_vars(Start(t)) /\ WF_vars(EndTui(t)) /\ WF_vars(Finalize(t))
                     /\ WF_vars(WriterEnd(t)) /\ WF_vars(PresenceIdle(t)) /\ WF_vars(PathB(t))
Spec == Init /\ [][Next]_vars /\ Fair

DoneOnce == \A t \in T : adds[t] <= 1
NoContinuationDone == \A t \in T : kind[t] = "cont" => view[t] # "done"
DoneOnlyAfterOwnEnd == \A t \in T : view[t] = "done" => st[t] \in {"ended", "final"}
HourglassEventuallyClears == \A t \in T : (st[t] = "final") ~> (view[t] # "pending")
=============================================================================
