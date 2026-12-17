----------------------------- MODULE RoutineRun -----------------------------
EXTENDS Naturals
CONSTANTS Mode, Policy, OncePerWindow

VARIABLE s
vars == <<s>>
Runs == 1..2
Windows == {2, 4}
WindowEnd == [slot \in 0..4 |-> IF slot \in {1, 3} THEN slot + 1 ELSE 0]
CanCheck == ~OncePerWindow \/ (WindowEnd[s.now] # 0 /\ s.now >= s.quietUntil)
PreparedTarget == IF Mode = "thread" THEN s.run ELSE 0

Init ==
    s = [run |-> 0, phase |-> "due", now |-> 0, seen |-> 0, quietUntil |-> 0,
         pending |-> 0, pendingEnd |-> 0, lateCheck |-> FALSE, checked |-> {},
         fires |-> [end \in Windows |-> 0], duplicateDetection |-> FALSE,
         posts |-> [run \in Runs |-> 0], target |-> [run \in Runs |-> 0],
         outcome |-> [run \in Runs |-> "none"], commit |-> 0, requiredUntil |-> 0]

Advance == s.now < 4 /\ s' = [s EXCEPT !.now = @ + 1]
Claim ==
    /\ s.phase = "due" /\ s.run < 2
    /\ s' = [s EXCEPT !.run = @ + 1, !.phase = "claimed"]

SkipCheck ==
    /\ s.phase = "claimed" /\ ~CanCheck
    /\ s' = [s EXCEPT !.phase = "terminal", !.outcome[s.run] = "skipped"]

Check ==
    /\ s.phase = "claimed" /\ CanCheck
    /\ \E detection \in 0..2:
        LET emits == (Mode # "script" \/ Policy = "script_agent")
                    /\ detection \notin {0, s.seen}
        IN s' = [s EXCEPT !.checked = @ \cup {s.now}, !.lateCheck = @ \/ s.now < s.requiredUntil,
                          !.phase = IF emits THEN "ready" ELSE "terminal",
                          !.outcome[s.run] = IF emits THEN @ ELSE "script",
                          !.pending = detection,
                          !.pendingEnd = IF OncePerWindow THEN WindowEnd[s.now] ELSE 0]

Rollback ==
    /\ s.phase \in {"claimed", "ready"}
    /\ \E result \in {"failed", "interrupted", "paused"}:
         s' = [s EXCEPT !.phase = "terminal", !.outcome[s.run] = result]

CommitAnnounce ==
    /\ s.phase = "ready"
    /\ s' = [s EXCEPT !.phase = "terminal", !.outcome[s.run] = "input_enqueued",
                      !.posts[s.run] = @ + 1,
                      !.target[s.run] = IF Policy = "shared_thread" THEN 1
                                        ELSE IF Policy = "primary_fallback" THEN 0
                                        ELSE PreparedTarget,
                      !.commit = s.pending, !.requiredUntil = s.pendingEnd,
                      !.seen = IF Policy = "drop_checkpoint" THEN @ ELSE s.pending,
                      !.quietUntil = IF Policy = "drop_quiet" THEN @ ELSE s.pendingEnd,
                      !.fires = IF s.pendingEnd = 0 THEN @
                                ELSE [@ EXCEPT ![s.pendingEnd] = @ + 1],
                      !.duplicateDetection = @ \/ s.pending = s.commit]

SplitEnqueue ==
    /\ Policy = "split_enqueue" /\ s.phase = "ready" /\ s.posts[s.run] = 0
    /\ s' = [s EXCEPT !.posts[s.run] = 1, !.target[s.run] = PreparedTarget]

Resend ==
    /\ Policy = "resend" /\ s.phase = "terminal" /\ s.posts[s.run] = 1
    /\ s' = [s EXCEPT !.posts[s.run] = 2]

NextRun == s.phase = "terminal" /\ s.run < 2 /\ s' = [s EXCEPT !.phase = "due"]
Work == SkipCheck \/ Check \/ Rollback \/ CommitAnnounce
Next == Advance \/ Claim \/ Work \/ NextRun \/ SplitEnqueue \/ Resend
Spec == Init /\ [][Next]_vars /\ WF_vars(Work)

NoDuplicateInput == \A run \in Runs: s.posts[run] <= 1
EnqueueAndCompletionAtomic ==
    \A run \in Runs: (s.posts[run] > 0) = (s.outcome[run] = "input_enqueued")
CheckpointCommitted == s.seen = s.commit
OutboxHasExpectedTarget ==
    \A run \in Runs: s.posts[run] > 0 => s.target[run] = IF Mode = "thread" THEN run ELSE 0
ScriptHasNoAgentInput == Mode = "script" => (\A run \in Runs: s.posts[run] = 0)
WindowQuietHasNoCheck == ~s.lateCheck
WindowClosedHasNoCheck == OncePerWindow => s.checked \subseteq {1, 3}
WindowAtMostOneInput == \A end \in Windows: s.fires[end] <= 1
WindowConsecutiveIdsFireOnce == ~s.duplicateDetection
ClaimEventuallyTerminates == (s.phase \in {"claimed", "ready"}) ~> (s.phase = "terminal")
=============================================================================
