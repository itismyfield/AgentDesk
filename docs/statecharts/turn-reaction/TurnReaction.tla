---------------------------- MODULE TurnReaction ----------------------------
\* Input-message completion reaction on a Claude O channel: two serial native-custody turns.
\* Owner "current": watcher Path B only (the bridge leaves before terminal delivery).
\* Owner "writer_end": the O writer's post completes its own anchor (design r2).
\* Owner "settle": the native settlement captures a durable O pending entry before its row
\* clear; once O has posted the run, the entry completes the input and is then retired.
EXTENDS Naturals
CONSTANT Owner, Guarded, PathBGuarded, BridgeClears, BridgeMarks, Durable, AllowRestart
T == {1, 2}
VARIABLES st, kind, watcher, posted, work, view, live, adds, pb, bs, rs
vars == <<st, kind, watcher, posted, work, view, live, adds, pb, bs, rs>>

Init == /\ st = [t \in T |-> "wait"]
        /\ kind \in [T -> {"user", "cont"}]
        /\ watcher = FALSE
        /\ posted = [t \in T |-> FALSE]
        /\ work = [t \in T |-> "none"]
        /\ view = [t \in T |-> "none"]
        /\ live = [t \in T |-> FALSE]
        /\ adds = [t \in T |-> 0]
        /\ pb = [t \in T |-> FALSE]
        /\ bs = [t \in T |-> "idle"]
        /\ rs = FALSE

\* The reconciler: pending -> done; done while live is a no-op; otherwise a cold terminal
\* removes every reaction and adds done again. A guarded call completes only a pending target.
Complete(t, guarded) ==
    IF view[t] = "pending"
    THEN /\ view' = [view EXCEPT ![t] = "done"] /\ live' = [live EXCEPT ![t] = TRUE]
         /\ adds' = [adds EXCEPT ![t] = @ + 1]
    ELSE IF guarded \/ (view[t] = "done" /\ live[t])
         THEN UNCHANGED <<view, live, adds>>
         ELSE /\ view' = [view EXCEPT ![t] = "done"] /\ live' = [live EXCEPT ![t] = TRUE]
              /\ adds' = [adds EXCEPT ![t] = IF @ < 2 THEN @ + 1 ELSE 2]
\* The bridge's neutral clear: a live finished target stays, anything else loses its reactions.
Clear(t) ==
    IF view[t] = "done" /\ live[t] THEN UNCHANGED <<view, live>>
    ELSE /\ view' = [view EXCEPT ![t] = "none"] /\ live' = [live EXCEPT ![t] = FALSE]

Start(t) == /\ st[t] = "wait" /\ (t = 1 \/ st[1] = "final")
            /\ st' = [st EXCEPT ![t] = "run"]
            /\ view' = [view EXCEPT ![t] = IF kind[t] = "user" THEN "pending" ELSE "none"]
            /\ live' = [live EXCEPT ![t] = kind[t] = "user"]
            /\ UNCHANGED <<kind, watcher, posted, work, adds, pb, bs, rs>>
EndTui(t) == /\ st[t] = "run" /\ st' = [st EXCEPT ![t] = "ended"]
             /\ UNCHANGED <<kind, watcher, posted, work, view, live, adds, pb, bs, rs>>
Attach == /\ ~watcher /\ watcher' = TRUE
          /\ UNCHANGED <<st, kind, posted, work, view, live, adds, pb, bs, rs>>
\* Path B reads the live row or its pre-relay copy, so it may also run after the row clear.
PathB(t) == /\ watcher /\ st[t] \in {"ended", "final"} /\ kind[t] = "user" /\ ~pb[t]
            /\ pb' = [pb EXCEPT ![t] = TRUE] /\ Complete(t, PathBGuarded)
            /\ UNCHANGED <<st, kind, watcher, posted, work, bs, rs>>
\* The native settlement record, before the row CAS: it captures the O pending entry.
Record(t) == /\ Owner = "settle" /\ st[t] = "ended" /\ kind[t] = "user" /\ work[t] = "none"
             /\ work' = [work EXCEPT ![t] = "owed"]
             /\ UNCHANGED <<st, kind, watcher, posted, view, live, adds, pb, bs, rs>>
\* Only when the bridge runs terminal delivery for this turn: its early neutral clear.
BridgeClear(t) == /\ BridgeClears /\ st[t] = "ended" /\ bs[t] = "idle"
                  /\ bs' = [bs EXCEPT ![t] = "cleared"]
                  /\ IF kind[t] = "user" THEN Clear(t) ELSE UNCHANGED <<view, live>>
                  /\ UNCHANGED <<st, kind, watcher, posted, work, adds, pb, rs>>
\* The row clear: native cleanup, or the bridge's end (its unguarded done when BridgeMarks).
Finalize(t) == /\ st[t] = "ended"
               /\ ~BridgeClears \/ bs[t] = "cleared"
               /\ Owner # "settle" \/ kind[t] = "cont" \/ work[t] # "none"
               /\ st' = [st EXCEPT ![t] = "final"]
               /\ IF BridgeMarks /\ kind[t] = "user" THEN Complete(t, FALSE)
                  ELSE UNCHANGED <<view, live, adds>>
               /\ UNCHANGED <<kind, watcher, posted, work, pb, bs, rs>>
\* O posts the run's last piece; the r2 writer owner arms its in-memory completion here.
Post(t) == /\ st[t] \in {"ended", "final"} /\ ~posted[t]
           /\ posted' = [posted EXCEPT ![t] = TRUE]
           /\ work' = [work EXCEPT ![t] = IF Owner = "writer_end" /\ kind[t] = "user"
                                         THEN "owed" ELSE @]
           /\ UNCHANGED <<st, kind, watcher, view, live, adds, pb, bs, rs>>
\* The owner's completion: the writer hook, or the settled entry once O posted the run.
React(t) == /\ work[t] = "owed" /\ (Owner = "writer_end" \/ posted[t])
            /\ work' = [work EXCEPT ![t] = "done"] /\ Complete(t, Guarded)
            /\ UNCHANGED <<st, kind, watcher, posted, pb, bs, rs>>
\* One dcserver restart: memory is lost; durable completion work survives.
Restart == /\ AllowRestart /\ ~rs /\ rs' = TRUE
           /\ live' = [t \in T |-> FALSE]
           /\ work' = [t \in T |-> IF Durable \/ work[t] # "owed" THEN work[t] ELSE "none"]
           /\ UNCHANGED <<st, kind, watcher, posted, view, adds, pb, bs>>
Evict(t) == /\ view[t] = "done" /\ live[t] /\ live' = [live EXCEPT ![t] = FALSE]
            /\ UNCHANGED <<st, kind, watcher, posted, work, view, adds, pb, bs, rs>>

Next == \/ Attach \/ Restart
        \/ \E t \in T : \/ Start(t) \/ EndTui(t) \/ PathB(t) \/ Record(t) \/ BridgeClear(t)
                        \/ Finalize(t) \/ Post(t) \/ React(t) \/ Evict(t)
Fair == \A t \in T : /\ WF_vars(Start(t)) /\ WF_vars(EndTui(t)) /\ WF_vars(PathB(t))
                     /\ WF_vars(Record(t)) /\ WF_vars(BridgeClear(t)) /\ WF_vars(Finalize(t))
                     /\ WF_vars(Post(t)) /\ WF_vars(React(t))
Spec == Init /\ [][Next]_vars /\ Fair

DoneOnce == \A t \in T : adds[t] <= 1
NoContinuationDone == \A t \in T : kind[t] = "cont" => view[t] # "done"
DoneOnlyAfterOwnEnd == \A t \in T : view[t] = "done" => st[t] \in {"ended", "final"}
HourglassEventuallyClears == \A t \in T : (st[t] = "final") ~> (view[t] # "pending")
SuccessfulInputEventuallyDone == \A t \in T : kind[t] = "user" => <>[](view[t] = "done")
=============================================================================
