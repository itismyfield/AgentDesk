---------------------------- MODULE TurnReaction ----------------------------
\* Input-message completion reaction on a Claude O channel: two serial turns, each either a
\* native-custody turn or a watcher-delegated non-native turn.
\* Owner "current": watcher Path B only (the bridge leaves before terminal delivery).
\* Owner "writer_end": the O writer's post completes its own anchor (design r2).
\* Owner "settle": the durable native settlement owes a reaction; a separate store keeps the
\* owed work, a recovery scan rebuilds it from the settlement, and the work completes the
\* exact episode only after O posted the whole run.
\* Turn 1 may have been queued one generation before the restart that starts it, and may end
\* with a closer the proof has to accept: no `result` record, or a raw last record without a
\* newline that the capture cursor never passes.
EXTENDS Naturals
CONSTANT Owner, Guarded, PathBGuarded, BridgeClears, BridgeMarks, Durable, AllowRestart,
         NativeGuard, OwnerChecked, WholePost, FailAware, NativeProof, CaptureCanFail,
         Recovery, SharedStore, AllowRollback, AllowRerun, AllowOutsideClear, Shapes,
         RangeComplete, RawWitness, GenRule, AllowPromote
T == {1, 2}
VARIABLES st, kind, native, fail, shape, watcher, post, sett, work, view, live, adds, pb,
          bs, rs, rb, ep, rr, xc, og, eg
vars == <<st, kind, native, fail, shape, watcher, post, sett, work, view, live, adds, pb,
          bs, rs, rb, ep, rr, xc, og, eg>>
Fixed == <<kind, native, fail, shape>>
Term == {"done", "failed"}
\* Owed work: written at the settlement with the pending owner captured, or rebuilt by the
\* recovery scan with nothing captured.
Owed == {"owed", "owedR"}
Gen == IF rs THEN 2 ELSE 1

Init == /\ st = [t \in T |-> "wait"]
        /\ kind \in {<<k, "user">> : k \in {"user", "cont"}}
        /\ native \in [T -> BOOLEAN]
        \* An error run and an odd run shape are enough on turn 1.
        /\ fail \in {<<f, FALSE>> : f \in BOOLEAN}
        /\ shape \in {<<k, "plain">> : k \in Shapes}
        /\ watcher \in {w \in BOOLEAN : (\E t \in T : ~native[t]) => w}
        /\ post = [t \in T |-> "none"]
        /\ sett = [t \in T |-> FALSE]
        /\ work = [t \in T |-> "none"]
        /\ view = [t \in T |-> "none"]
        /\ live = [t \in T |-> FALSE]
        /\ adds = [t \in T |-> 0]
        /\ pb = [t \in T |-> FALSE]
        /\ bs = [t \in T |-> "idle"]
        /\ rs = FALSE
        /\ rb = FALSE
        /\ ep = 1
        /\ rr = "none"
        /\ xc = [t \in T |-> FALSE]
        /\ og = 0
        /\ eg = 0

\* The reconciler: a foreign owner is refused; pending -> terminal; a live terminal is a no-op;
\* otherwise a cold terminal removes every reaction and adds the mark again. A guarded call
\* changes only a pending target.
Complete(t, guarded, mark, ours) ==
    IF ~ours THEN UNCHANGED <<view, live, adds>>
    ELSE IF view[t] = "pending"
    THEN /\ view' = [view EXCEPT ![t] = mark] /\ live' = [live EXCEPT ![t] = TRUE]
         /\ adds' = [adds EXCEPT ![t] = @ + 1]
    ELSE IF guarded \/ (view[t] \in Term /\ live[t])
         THEN UNCHANGED <<view, live, adds>>
         ELSE /\ view' = [view EXCEPT ![t] = mark] /\ live' = [live EXCEPT ![t] = TRUE]
              /\ adds' = [adds EXCEPT ![t] = IF @ < 2 THEN @ + 1 ELSE 2]
\* The bridge's neutral clear: a live finished target stays, anything else loses its reactions.
Clear(t) ==
    IF view[t] \in Term /\ live[t] THEN UNCHANGED <<view, live>>
    ELSE /\ view' = [view EXCEPT ![t] = "none"] /\ live' = [live EXCEPT ![t] = FALSE]

\* A watcher-delegated non-native turn exists only with the watcher relaying it (see Init).
Start(t) == /\ st[t] = "wait" /\ (t = 1 \/ st[1] = "final")
            /\ st' = [st EXCEPT ![t] = "run"]
            /\ view' = [view EXCEPT ![t] = IF kind[t] = "user" THEN "pending" ELSE "none"]
            /\ live' = [live EXCEPT ![t] = kind[t] = "user"]
            \* A head queued at generation 1 keeps that generation as its reaction owner when a
            \* later generation promotes it; the native episode carries the current generation.
            /\ og' = IF t # 1 THEN og ELSE IF AllowPromote THEN 1 ELSE Gen
            /\ eg' = IF t = 1 THEN Gen ELSE eg
            /\ UNCHANGED <<Fixed, watcher, post, sett, work, adds, pb, bs, rs, rb, ep, rr>>
            /\ UNCHANGED xc
EndTui(t) == /\ st[t] = "run" /\ st' = [st EXCEPT ![t] = "ended"]
             /\ UNCHANGED <<Fixed, watcher, post, sett, work, view, live, adds, pb, bs, rs, rb,
                            ep, rr>>
             /\ UNCHANGED <<xc, og, eg>>
Attach == /\ ~watcher /\ watcher' = TRUE
          /\ UNCHANGED <<st, Fixed, post, sett, work, view, live, adds, pb, bs, rs, rb, ep, rr>>
          /\ UNCHANGED <<xc, og, eg>>
\* Path B reads the live row or its pre-relay copy. With NativeGuard it leaves a native turn's
\* reaction to that turn's settlement owner.
PathB(t) == /\ watcher /\ st[t] \in {"ended", "final"} /\ kind[t] = "user" /\ ~pb[t]
            /\ pb' = [pb EXCEPT ![t] = TRUE]
            /\ IF native[t] /\ NativeGuard THEN UNCHANGED <<view, live, adds>>
               ELSE Complete(t, PathBGuarded, "done", TRUE)
            /\ UNCHANGED <<st, Fixed, watcher, post, sett, work, bs, rs, rb, ep, rr>>
            /\ UNCHANGED <<xc, og, eg>>
\* The durable native settlement, before the row CAS. Its owed-work write may fail.
Record(t) == /\ Owner = "settle" /\ native[t] /\ st[t] = "ended" /\ ~sett[t]
             /\ sett' = [sett EXCEPT ![t] = TRUE]
             /\ \/ work' = [work EXCEPT ![t] = IF kind[t] = "user" THEN "owed" ELSE @]
                \/ CaptureCanFail /\ UNCHANGED work
             /\ UNCHANGED <<st, Fixed, watcher, post, view, live, adds, pb, bs, rs, rb, ep, rr>>
             /\ UNCHANGED <<xc, og, eg>>
\* The recovery scan rebuilds owed work from a durable Executed settlement with no record.
Recover(t) == /\ Owner = "settle" /\ Recovery /\ sett[t] /\ kind[t] = "user"
              /\ work[t] = "none"
              /\ work' = [work EXCEPT ![t] = "owedR"]
              /\ UNCHANGED <<st, Fixed, watcher, post, sett, view, live, adds, pb, bs, rs, rb,
                             ep, rr>>
              /\ UNCHANGED <<xc, og, eg>>
BridgeClear(t) == /\ BridgeClears /\ native[t] /\ st[t] = "ended" /\ bs[t] = "idle"
                  /\ bs' = [bs EXCEPT ![t] = "cleared"]
                  /\ IF kind[t] = "user" THEN Clear(t) ELSE UNCHANGED <<view, live>>
                  /\ UNCHANGED <<st, Fixed, watcher, post, sett, work, adds, pb, rs, rb, ep, rr>>
                  /\ UNCHANGED <<xc, og, eg>>
\* The row clear: native cleanup after its settlement, or the bridge's end.
Finalize(t) == /\ st[t] = "ended"
               /\ ~BridgeClears \/ ~native[t] \/ bs[t] = "cleared"
               /\ Owner # "settle" \/ ~native[t] \/ sett[t]
               /\ st' = [st EXCEPT ![t] = "final"]
               /\ IF BridgeMarks /\ native[t] /\ kind[t] = "user"
                  THEN Complete(t, FALSE, "done", TRUE)
                  ELSE UNCHANGED <<view, live, adds>>
               /\ UNCHANGED <<Fixed, watcher, post, sett, work, pb, bs, rs, rb, ep, rr>>
               /\ UNCHANGED <<xc, og, eg>>
\* O posts a native run's pieces: some, then all. The r2 writer owner arms its hook at the end.
PostPart(t) == /\ native[t] /\ st[t] \in {"ended", "final"} /\ post[t] = "none"
               /\ post' = [post EXCEPT ![t] = "part"]
               /\ UNCHANGED <<st, Fixed, watcher, sett, work, view, live, adds, pb, bs, rs, rb,
                              ep, rr>>
               /\ UNCHANGED <<xc, og, eg>>
PostAll(t) == /\ post[t] = "part" /\ post' = [post EXCEPT ![t] = "all"]
              /\ work' = [work EXCEPT ![t] = IF Owner = "writer_end" /\ kind[t] = "user"
                                            THEN "owed" ELSE @]
              /\ UNCHANGED <<st, Fixed, watcher, sett, view, live, adds, pb, bs, rs, rb, ep, rr>>
              /\ UNCHANGED <<xc, og, eg>>
\* The run proof: the whole run is posted (or only part, as a mutant), and the proof mode
\* accepts the run's shape. "odd": joined, no output or a large session. "soft": the closer is
\* `turn_duration` or `stop_hook_summary`, which the settled range ends on. "raw": the closer
\* has no newline, so the capture cursor stops at its start and only its witness proves it.
Proved(t) == /\ post[t] = "all" \/ (~WholePost /\ post[t] = "part")
             /\ \/ shape[t] = "plain"
                \/ shape[t] = "odd" /\ NativeProof
                \/ shape[t] = "soft" /\ NativeProof /\ RangeComplete
                \/ shape[t] = "raw" /\ NativeProof /\ RawWitness
\* The guarded call's episode check on turn 1's target. Captured work pins the pending owner
\* and its start attempt; recovered work has only the generation rule.
GenOK == IF GenRule = "eq" THEN og = eg ELSE og <= eg
Ours(t) == \/ ~OwnerChecked \/ t # 1
           \/ work[t] = "owed" /\ ep = 1 /\ (GenRule = "le" \/ og = eg)
           \/ work[t] = "owedR" /\ GenOK
Mark(t) == IF fail[t] /\ FailAware THEN "failed" ELSE "done"
React(t) == /\ work[t] \in Owed
            /\ Owner = "writer_end" \/ Proved(t)
            /\ work' = [work EXCEPT ![t] = "done"]
            /\ Complete(t, Guarded, Mark(t), Ours(t))
            /\ UNCHANGED <<st, Fixed, watcher, post, sett, pb, bs, rs, rb, ep, rr>>
            /\ UNCHANGED <<xc, og, eg>>
\* A later execution of turn 1's message: a new episode owns the same target.
Rerun == /\ AllowRerun /\ rr = "none" /\ st[1] = "final" /\ kind[1] = "user" /\ native[1]
         /\ rr' = "run" /\ ep' = 2
         /\ view' = [view EXCEPT ![1] = "pending"] /\ live' = [live EXCEPT ![1] = TRUE]
         /\ adds' = [adds EXCEPT ![1] = 0] /\ xc' = [xc EXCEPT ![1] = FALSE]
         /\ og' = Gen
         /\ UNCHANGED <<st, Fixed, watcher, post, sett, work, pb, bs, rs, rb, eg>>
RerunEnd == /\ rr = "run" /\ rr' = "ended"
            /\ UNCHANGED <<st, Fixed, watcher, post, sett, work, view, live, adds, pb, bs, rs, rb,
                           ep>>
            /\ UNCHANGED <<xc, og, eg>>
RerunDone == /\ rr = "ended" /\ rr' = "done" /\ Complete(1, TRUE, "done", TRUE)
             /\ UNCHANGED <<st, Fixed, watcher, post, sett, work, pb, bs, rs, rb, ep>>
             /\ UNCHANGED <<xc, og, eg>>
\* One dcserver restart: memory is lost; durable work survives.
Restart == /\ AllowRestart /\ ~rs /\ rs' = TRUE
           /\ live' = [t \in T |-> FALSE]
           /\ work' = [t \in T |-> IF Durable \/ work[t] \notin Owed THEN work[t] ELSE "none"]
           /\ UNCHANGED <<st, Fixed, watcher, post, sett, view, adds, pb, bs, rb, ep, rr>>
           /\ UNCHANGED <<xc, og, eg>>
\* One rollback to the previous binary: its catch-up projection consumes a posted entry from a
\* shared pending file and leaves no record.
Rollback == /\ AllowRollback /\ ~rb /\ rb' = TRUE
            /\ work' = [t \in T |-> IF SharedStore /\ work[t] \in Owed /\ post[t] = "all"
                                    THEN "none" ELSE work[t]]
            /\ UNCHANGED <<st, Fixed, watcher, post, sett, view, live, adds, pb, bs, rs, ep, rr>>
            /\ UNCHANGED <<xc, og, eg>>
\* A clear the owner does not control: the health watchdog or the 7-day intake sweep.
OutsideClear(t) == /\ AllowOutsideClear /\ view[t] = "pending"
                   /\ view' = [view EXCEPT ![t] = "none"] /\ live' = [live EXCEPT ![t] = FALSE]
                   /\ xc' = [xc EXCEPT ![t] = TRUE]
                   /\ UNCHANGED <<st, Fixed, watcher, post, sett, work, adds, pb, bs, rs, rb, ep,
                                  rr, og, eg>>
Evict(t) == /\ view[t] \in Term /\ live[t] /\ live' = [live EXCEPT ![t] = FALSE]
            /\ UNCHANGED <<st, Fixed, watcher, post, sett, work, view, adds, pb, bs, rs, rb, ep,
                           rr>>
            /\ UNCHANGED <<xc, og, eg>>

Next == \/ Attach \/ Restart \/ Rollback \/ Rerun \/ RerunEnd \/ RerunDone
        \/ \E t \in T : \/ Start(t) \/ EndTui(t) \/ PathB(t) \/ Record(t) \/ Recover(t)
                        \/ BridgeClear(t) \/ Finalize(t) \/ PostPart(t) \/ PostAll(t)
                        \/ React(t) \/ OutsideClear(t) \/ Evict(t)
Fair == /\ \A t \in T : /\ WF_vars(Start(t)) /\ WF_vars(EndTui(t))
                        /\ WF_vars(PathB(t)) /\ WF_vars(Record(t))
                        /\ WF_vars(Recover(t)) /\ WF_vars(BridgeClear(t))
                        /\ WF_vars(Finalize(t)) /\ WF_vars(PostPart(t))
                        /\ WF_vars(PostAll(t)) /\ WF_vars(React(t))
        /\ WF_vars(RerunEnd) /\ WF_vars(RerunDone)
Spec == Init /\ [][Next]_vars /\ Fair

Own(t) == ~(t = 1 /\ ep = 2)
DoneOnce == \A t \in T : adds[t] <= 1
NoContinuationDone == \A t \in T : kind[t] = "cont" => view[t] \notin Term
DoneOnlyAfterOwnEnd == \A t \in T : view[t] \in Term => st[t] \in {"ended", "final"}
DoneOnlyAfterWholePost == \A t \in T : native[t] /\ Own(t) /\ view[t] \in Term => post[t] = "all"
FailedRunNeverDone == \A t \in T : native[t] /\ fail[t] /\ Own(t) => view[t] # "done"
NoMarkAfterOutsideClear == \A t \in T : native[t] /\ xc[t] => view[t] \notin Term
NoForeignEpisodeCompletion == ep = 2 /\ view[1] \in Term => rr \in {"ended", "done"}
HourglassEventuallyClears == \A t \in T : (st[t] = "final") ~> (view[t] # "pending")
SuccessfulInputEventuallyDone ==
    \A t \in T : (kind[t] = "user" /\ ~fail[t]) => <>[](view[t] = "done" \/ xc[t])
=============================================================================
