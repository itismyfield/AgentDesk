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
=============================================================================
