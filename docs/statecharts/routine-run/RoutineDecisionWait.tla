------------------------ MODULE RoutineDecisionWait ------------------------
EXTENDS Naturals
CONSTANT Policy

VARIABLE s
vars == <<s>>
Workers == {1, 2}
None == "none"

Init == s = [run |-> "running", routine |-> "claimed", request |-> "absent",
             choice |-> None, clock |-> "early", seen |-> [w \in Workers |-> None],
             operator |-> FALSE, owed |-> FALSE, resumes |-> 0, told |-> 0,
             tick |-> "idle", crashes |-> 0]

Ask ==
    /\ s.run = "running"
    /\ IF Policy = "split_ask"
       THEN s' = [s EXCEPT !.run = "paused", !.routine = "decision"]
       ELSE s' = [s EXCEPT !.run = "paused", !.routine = "decision", !.request = "open"]
AskLate ==
    /\ Policy = "split_ask" /\ s.run = "paused" /\ s.request = "absent" /\ s.crashes = 0
    /\ s' = [s EXCEPT !.request = "open"]
Refuse ==
    /\ s.run = "running"
    /\ s' = [s EXCEPT !.run = "failed", !.routine = "manual"]

Choose ==
    /\ s.request = "open" /\ s.choice = None
    /\ \E choice \in {"go", "reject"}: s' = [s EXCEPT !.choice = choice]
Due == s.clock = "early" /\ s' = [s EXCEPT !.clock = "late"]

Verdict == IF s.choice = "go" THEN "selected"
           ELSE IF s.choice = "reject" THEN "rejected"
           ELSE IF s.clock = "late" THEN "expired" ELSE None
Read(w) ==
    /\ s.request \in {"open", "closed"} /\ s.run = "paused"
    /\ s.seen[w] = None /\ Verdict # None
    /\ (Policy = "fixed" => \A other \in Workers: s.seen[other] = None)
    /\ s' = [s EXCEPT !.seen[w] = Verdict]
Settle(w) ==
    LET verdict == IF Policy = "stale_expiry" THEN s.seen[w] ELSE Verdict
        first == s.run = "paused"
        frees == s.routine = "decision" /\ ~s.operator
    IN /\ s.seen[w] # None
       /\ s' = [s EXCEPT
            !.seen[w] = None,
            !.run = IF ~first THEN @ ELSE IF verdict = "selected" THEN "succeeded" ELSE verdict,
            !.request = IF verdict = "expired" THEN "closed" ELSE @,
            !.routine = IF Policy = "double_resume" \/ (first /\ frees) THEN "enabled" ELSE @,
            !.owed = IF first \/ Policy = "double_resume" THEN TRUE ELSE @,
            !.resumes = IF Policy = "double_resume" \/ first THEN @ + 1 ELSE @]

ManualResume ==
    /\ s.routine = "decision" /\ ~s.operator
    /\ s' = [s EXCEPT !.routine = "enabled", !.operator = TRUE]

StartTick ==
    /\ s.routine = "enabled" /\ s.owed /\ s.tick = "idle"
    /\ s' = [s EXCEPT !.tick = "running"]
EndTick ==
    /\ s.tick = "running"
    /\ s' = [s EXCEPT !.tick = "idle", !.owed = FALSE, !.told = @ + 1]
Crash ==
    /\ s.crashes = 0
    /\ s' = [s EXCEPT !.crashes = 1, !.tick = "idle", !.seen = [w \in Workers |-> None]]

Work == (\E w \in Workers: Read(w) \/ Settle(w)) \/ StartTick \/ EndTick
Next == Ask \/ AskLate \/ Refuse \/ Choose \/ Due \/ ManualResume \/ Crash \/ Work
Spec == Init /\ [][Next]_vars /\ WF_vars(Due) /\ WF_vars(Work)

WaitHasRequest == s.routine = "decision" => s.request # "absent"
ChoiceBeatsExpiry == s.run = "expired" => s.choice = None
ResumesOnce == s.resumes <= 1
ToldOnce == s.told <= 1
WaitEnds == (s.run = "paused") ~> (s.run \in {"succeeded", "rejected", "expired"})
AnswerDelivered == (s.run \in {"succeeded", "rejected", "expired"}) ~> (s.told = 1)

Generations == 1..2
ScreenInit == s = [phase |-> "running", runId |-> 1, generation |-> 0,
    ref |-> None, link |-> FALSE, viewer |-> None, clock |-> "early",
    absolute |-> FALSE, crashes |-> 0, lostLink |-> FALSE, observed |-> [w \in Workers |-> 0],
    observedRef |-> [w \in Workers |-> None],
    completions |-> [g \in Generations |-> 0], claims |-> [g \in Generations |-> 0],
    stale |-> FALSE, decision |-> FALSE, checkpoint |-> 0,
    consumed |-> 0, generalInput |-> 0]

AskScreen ==
    /\ s.phase = "running" /\ s.generation < 2 /\ ~s.absolute /\ ~s.decision
    /\ s' = [s EXCEPT !.phase = "waiting", !.generation = @ + 1,
              !.ref = IF s.generation = 0 THEN "a" ELSE "b", !.link = FALSE,
              !.viewer = None, !.lostLink = FALSE, !.clock = "early", !.checkpoint = s.generation + 1]
BindScreen ==
    /\ s.phase = "waiting" /\ s.clock = "early" /\ ~s.absolute
    /\ s' = [s EXCEPT !.phase = "linked", !.link = TRUE]
ClaimViewer ==
    /\ s.phase = "linked" /\ s.link /\ s.viewer = None
    /\ s' = [s EXCEPT !.viewer = "device_a"]
ReadScreen(w) ==
    /\ s.phase = "linked" /\ s.link /\ s.viewer # None
    /\ s.clock = "early" /\ ~s.absolute /\ s.observed[w] = 0
    /\ \E ref \in {s.ref, "wrong"}:
        s' = [s EXCEPT !.observed[w] = s.generation, !.observedRef[w] = ref]
CompleteScreen(w) ==
    LET observed == s.observed[w]
        valid == s.phase = "linked" /\ s.link /\ observed = s.generation
                  /\ s.observedRef[w] = s.ref /\ s.clock = "early" /\ ~s.absolute
        duplicate == Policy = "screen_double_resume" /\ observed = s.generation
                     /\ s.phase = "running" /\ s.claims[observed] = 1
                     /\ ~s.absolute
        old == Policy = "screen_stale_done" /\ s.phase = "linked" /\ s.link
               /\ observed # s.generation /\ s.clock = "early" /\ ~s.absolute
    IN /\ observed \in Generations
       /\ valid \/ duplicate \/ old
       /\ s.completions[s.generation] < 2
       /\ s' = [s EXCEPT !.phase = "ready", !.link = FALSE, !.viewer = None,
                 !.observed[w] = 0, !.observedRef[w] = None, !.completions[s.generation] = @ + 1,
                 !.stale = @ \/ old]
RejectDuplicate(w) ==
    /\ s.observed[w] \in Generations
    /\ s.observed[w] = s.generation
    /\ (s.phase # "linked" \/ s.observedRef[w] # s.ref)
    /\ s' = [s EXCEPT !.observed[w] = 0, !.observedRef[w] = None]
RejectOldGeneration(w) ==
    /\ s.observed[w] # 0 /\ s.observed[w] # s.generation
    /\ s' = [s EXCEPT !.observed[w] = 0, !.observedRef[w] = None]
ExpireLink ==
    /\ s.phase \in {"waiting", "linked", "ready"} /\ s.clock = "early"
    /\ s' = [s EXCEPT !.clock = "late", !.link = FALSE, !.viewer = None]
ExpireRoutine ==
    /\ ~s.absolute
    /\ s' = [s EXCEPT !.absolute = TRUE]
ExpireScreen ==
    /\ s.phase \in {"waiting", "linked", "ready"}
    /\ s.absolute \/ (s.phase # "ready" /\ s.clock = "late")
    /\ Policy # "screen_lost_link" \/ ~s.lostLink \/ s.absolute
    /\ s' = [s EXCEPT !.phase = "expired", !.ref = None, !.link = FALSE,
              !.viewer = None]
Restart ==
    /\ s.crashes = 0
    /\ s' = [s EXCEPT !.crashes = 1, !.link = FALSE, !.viewer = None,
              !.lostLink = @ \/ (s.phase = "linked" /\ s.link),
              !.phase = IF s.phase = "resuming" \/ (s.phase = "running" /\ s.generation > 0) THEN "interrupted" ELSE @,
              !.observed = [w \in Workers |-> 0],
              !.observedRef = [w \in Workers |-> None],
              !.ref = IF s.phase = "resuming" THEN None ELSE @]
RecoverWaiting == ExpireScreen
ReRequest == /\ s.phase = "waiting" /\ BindScreen
ResumeClaim ==
    /\ s.phase = "ready" /\ ~s.absolute
    /\ s.claims[s.generation] < 2
    /\ s' = [s EXCEPT !.phase = "resuming", !.ref = None,
              !.claims[s.generation] = @ + 1, !.consumed = s.checkpoint]
RecoverReady == /\ s.phase = "ready" /\ ~s.absolute /\ ResumeClaim
ResumeTick ==
    /\ s.phase = "resuming"
    /\ s' = [s EXCEPT !.phase = "running"]
FinishScreenRun ==
    /\ s.phase = "running"
    /\ s' = [s EXCEPT !.phase = "finished"]
RecoverInterrupted ==
    /\ s.phase = "resuming" \/ (s.phase = "running" /\ s.generation > 0)
    /\ s' = [s EXCEPT !.phase = "interrupted", !.ref = None]
AskDecision ==
    /\ s.phase = "running"
    /\ s' = [s EXCEPT !.phase = "decision_wait", !.decision = TRUE]
FinishDecision ==
    /\ s.phase = "decision_wait"
    /\ s' = [s EXCEPT !.phase = "finished", !.decision = FALSE]
CompleteGeneral ==
    /\ s.phase = "running" /\ s.generation = 0
    /\ s' = [s EXCEPT !.phase = "finished", !.generalInput = 1]
ScreenTime == ExpireLink \/ ExpireRoutine
ScreenUpkeep == ExpireScreen \/ RecoverWaiting
ScreenExecution == ResumeClaim \/ RecoverReady \/ ResumeTick \/ FinishScreenRun \/ FinishDecision
ScreenNext == AskScreen \/ BindScreen \/ ClaimViewer \/ AskDecision \/ CompleteGeneral
    \/ (\E w \in Workers: ReadScreen(w) \/ CompleteScreen(w) \/ RejectDuplicate(w) \/ RejectOldGeneration(w))
    \/ ScreenTime \/ ScreenUpkeep \/ Restart \/ ReRequest \/ ScreenExecution \/ RecoverInterrupted
ScreenSpec == ScreenInit /\ [][ScreenNext]_vars
    /\ WF_vars(ExpireLink)
    /\ WF_vars(ScreenUpkeep) /\ WF_vars(ScreenExecution)

ScreenResumesOnce == \A g \in Generations: s.claims[g] <= 1
ScreenCompletesOnce == \A g \in Generations: s.completions[g] <= 1
OnlyCurrentScreenCompletes == ~s.stale
ScreenClaimAfterComplete == \A g \in Generations: s.claims[g] <= s.completions[g]
ScreenWaitIsExclusive == s.phase \in {"waiting", "linked", "ready"} => ~s.decision /\ s.ref # None
ExpiredReferenceInvalid == s.phase = "expired" => s.ref = None /\ ~s.link
SameScreenRun == s.runId = 1
ScreenNoGeneralInput == s.generation > 0 => s.generalInput = 0
ScreenCheckpointPreserved == s.phase = "resuming" => s.consumed = s.checkpoint
ScreenWaitEnds == (s.phase \in {"waiting", "linked"}) ~> (s.phase \notin {"waiting", "linked"})
ScreenReadyEnds == (s.phase = "ready") ~> (s.phase # "ready")
=============================================================================
