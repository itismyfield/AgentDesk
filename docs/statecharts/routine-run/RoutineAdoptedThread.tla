------------------------- MODULE RoutineAdoptedThread ---------------------------
\* The next routine run on an adopted result thread, its move to a new thread,
\* the human session it leaves alone and the JUDGED host of that session. See routine-adopted-thread.report.md.
\* The failed -> attention handoff is not modelled: this revision does not change it.
EXTENDS Naturals
CONSTANTS Kind,    \* "visible" | "silent"
          Owners,  \* subset of {"late", "committed", "parked", "dormant", "held"}
          Gate,    \* "mm2" | "a" | "aStartOnly" | "aFenced" | "aHeld"
          RollGate, \* the gate after a restart: the real content of piece W
          RestartAt, \* "any" | "terminal" (a stored body, no post) | "rest" (nothing owed)
          Fires,   \* how often the slot fires
          Iso,     \* "shared" | "perRun" | "perRunPrivate"
          Reader,  \* the reader this boot has: "mm2" | "r"
          Roll,    \* the reader after a restart
          Pin,     \* "warn" | "strict"
          Move,    \* "confirmed" | "any" | "never"
          Judge,   \* who records the host judgement: "both" | "admission" | "final" | "none"
          Faults,  \* subset of {commit,reserve,gone,forbidden,limited,server,save,restart,clear}
          Mut,     \* "none" | "sharedSource"
          RecoverDone \* what a recovered visible post completes: "none" | "evidence" | "any"
VARIABLES own, fence, sel, bound, canon, cleared, ctx, judged, reply, run, thr, pin, cur, made,
          badMove, posts, oPosts, wrong, starts, rec, boots, reader, saves, left, gate, cut
vars == <<own, fence, sel, bound, canon, cleared, ctx, judged, reply, run, thr, pin, cur, made,
          badMove, posts, oPosts, wrong, starts, rec, boots, reader, saves, left, gate, cut>>
human == <<sel, bound, canon, cleared, ctx, judged, reply>>
where == <<thr, pin, cur, made, badMove, saves>>
body  == <<posts, oPosts, wrong>>
life  == <<rec, cut, boots, reader, gate>>

Init == /\ own \in Owners /\ fence = FALSE /\ sel = "S" /\ bound = FALSE /\ canon = "human"
        /\ cleared = FALSE /\ ctx = FALSE /\ judged = "herdr" /\ reply = "none" /\ run = "idle"
        /\ thr = "ok" /\ pin = 1 /\ cur = 1 /\ made = 0 /\ badMove = FALSE /\ posts = 0
        /\ oPosts = 0 /\ wrong = FALSE /\ starts = 0 /\ rec = FALSE /\ cut = FALSE /\ boots = 0
        /\ reader = Reader /\ saves = 0 /\ left = Fires /\ gate = Gate

Rest == {"idle", "posted", "failed"}
Live == {"running", "terminal", "held"}
Isolated == Kind = "silent" \/ Iso # "shared"
\* channel_gate.rs:750-790 and adoption.rs:401-421.
Rule(g) == CASE own = "unselected" -> TRUE
             [] g = "mm2"     -> own = "late" /\ ~fence
             [] g = "aFenced" -> own \in {"late", "committed", "parked", "dormant"} /\ ~fence
             [] g = "aHeld"   -> TRUE
             [] OTHER         -> own \in {"late", "committed", "parked", "dormant"}
\* agent_executor.rs:1068-1144, start_deferral.rs:121-154.
Lost == thr \in {"gone", "forbidden"}
Moves == Move = "any" \/ (Move = "confirmed" /\ Lost)

Commit == /\ "commit" \in Faults /\ own = "late" /\ own' = "committed"
          /\ UNCHANGED <<fence, human, run, where, body, starts, life, left>>
Reserve == /\ "reserve" \in Faults /\ ~fence /\ own \in {"late", "committed", "parked"} /\ fence' = TRUE
           /\ UNCHANGED <<own, human, run, where, body, starts, life, left>>
Clear == /\ "clear" \in Faults /\ ~cleared /\ cleared' = TRUE /\ sel' = "none" /\ bound' = TRUE
         /\ UNCHANGED <<own, fence, canon, ctx, judged, reply, run, where, body, starts, life, left>>
Reply == /\ reply = "none" /\ reply' = (IF run \in Live THEN "queued" ELSE "running")
         /\ UNCHANGED <<own, fence, sel, bound, canon, cleared, ctx, judged, run, where, body, starts, life, left>>
ReplyStart == /\ reply = "queued" /\ run \notin Live /\ reply' = "running"
              /\ UNCHANGED <<own, fence, sel, bound, canon, cleared, ctx, judged, run, where, body, starts, life, left>>
ReplyEnd == /\ reply = "running" /\ reply' = "answered"
            /\ UNCHANGED <<own, fence, sel, bound, canon, cleared, ctx, judged, run, where, body, starts, life, left>>
\* The thread is lost or limited between runs. Losing the replacement too is another run's matter.
Damage(k) == /\ k \in Faults /\ thr = "ok" /\ run \in Rest /\ pin = 1 /\ made = 0 /\ thr' = k
             /\ UNCHANGED <<own, fence, human, run, pin, cur, made, badMove, saves, body, starts, life, left>>
Lift == /\ thr \in {"limited", "server"} /\ thr' = "ok"
        /\ UNCHANGED <<own, fence, human, run, pin, cur, made, badMove, saves, body, starts, life, left>>

\* A slot fires at most twice; every run starts with its own counters.
Fire == /\ left > 0 /\ run \in Rest /\ left' = left - 1
        /\ run' = IF Kind = "silent" THEN "checking" ELSE "resolve"
        /\ starts' = 0 /\ posts' = 0 /\ oPosts' = 0 /\ rec' = FALSE /\ cut' = FALSE
        /\ ctx' = FALSE /\ reply # "running"
        /\ UNCHANGED <<own, fence, sel, bound, canon, cleared, judged, reply, where, wrong, boots, reader, gate>>
\* resolve_or_create_routine_thread: the saved thread answers 200.
ResolveOk == /\ run = "resolve" /\ thr = "ok" /\ cur' = pin /\ run' = "checking"
             /\ UNCHANGED <<own, fence, human, thr, pin, made, badMove, saves, body, starts, life, left>>
\* The new thread has an O state of its own: Deferred, and the human session is not in it.
ResolveMove == /\ run = "resolve" /\ thr # "ok" /\ Moves
               /\ pin' = pin + 1 /\ cur' = pin + 1 /\ thr' = "ok" /\ made' = made + 1
               /\ own' = "late" /\ fence' = FALSE /\ badMove' = (badMove \/ ~Lost) /\ run' = "checking"
               /\ UNCHANGED <<human, saves, body, starts, life, left>>
\* agent_executor.rs:1124-1143: the thread exists, its pin was not stored.
ResolveUnsaved == /\ "save" \in Faults /\ saves = 0 /\ run = "resolve" /\ thr # "ok" /\ Moves
                  /\ saves' = 1 /\ made' = made + 1 /\ cur' = pin + 1
                  /\ run' = IF Pin = "strict" THEN "failed" ELSE "checking"
                  /\ UNCHANGED <<own, fence, human, thr, pin, badMove, body, starts, life, left>>
\* A thread that never moves leaves the run waiting; its own deadline fails it.
ResolveStuck == /\ run = "resolve" /\ Move = "never" /\ Lost /\ run' = "failed"
                /\ UNCHANGED <<own, fence, human, where, body, starts, life, left>>

\* A silent run skips resolve and O's gate, not the host judgement (admission.rs:36-53).
\* headless_turn.rs:161 (admission judgement), :169 (authorize), :999 (final judgement).
Authorize ==
    /\ run = "checking" /\ reply # "running"
    /\ IF Kind = "silent" \/ Rule(gate)
       THEN /\ run' = "running" /\ starts' = starts + 1
            /\ judged' = IF Judge = "none" THEN judged ELSE "tmux"
            /\ IF Isolated THEN UNCHANGED <<sel, bound, canon>>
               ELSE sel' = "none" /\ bound' = TRUE /\ canon' = "routine"
       ELSE /\ run' = "failed" /\ UNCHANGED <<starts, sel, bound, canon>>
            /\ judged' = IF Judge \in {"both", "admission"} THEN "tmux" ELSE judged
    /\ UNCHANGED <<own, fence, cleared, ctx, reply, where, body, life, left>>
Finish == /\ run = "running" /\ run' = "terminal"
          /\ UNCHANGED <<own, fence, human, where, body, starts, life, left>>
\* durable_outbox.rs:65-107 re-checks the gate. A recovered visible row posts through the
\* no-session branch (restore_inflight.rs:1579-1645), which writes no transcript.
Done == /\ RecoverDone # "none" /\ (RecoverDone = "any" \/ ~cut)
        /\ (Iso = "shared" \/ reader = "r")
Deliver ==
    /\ run = "terminal"
    /\ IF Kind = "silent" \/ Rule(IF gate = "aStartOnly" THEN "mm2" ELSE gate)
       THEN /\ posts' = posts + 1
            /\ oPosts' = IF Mut = "sharedSource" /\ own = "committed" THEN 1 ELSE oPosts
            /\ wrong' = (wrong \/ (own = "held" /\ Kind = "visible"))
            /\ ctx' = (/\ Kind = "visible" /\ Iso # "perRunPrivate" /\ (reader = "r" \/ Iso = "shared")
                       /\ (~rec \/ Done))
            /\ run' = IF rec /\ Kind = "visible" /\ ~Done THEN "held" ELSE "posted"
       ELSE run' = "held" /\ UNCHANGED <<posts, oPosts, wrong, ctx>>
    /\ UNCHANGED <<own, fence, sel, bound, canon, cleared, judged, reply, where, starts, life, left>>
HeldEnds == /\ run = "held" /\ run' = "failed"
            /\ UNCHANGED <<own, fence, human, where, body, starts, life, left>>
\* A running process is lost with no body (held) or with the part it had shown (cut).
Restart == /\ "restart" \in Faults /\ boots = 0 /\ boots' = 1 /\ reply # "running"
           /\ RestartAt = "terminal" => run = "terminal"
           /\ RestartAt = "rest" => run \in Rest
           /\ run' \in (CASE run # "running" -> {run} [] Kind = "silent" -> {"held"} [] OTHER -> {"held", "terminal"})
           /\ rec' = (run' = "terminal") /\ cut' = (run = "running" /\ run' = "terminal")
           /\ reader' = Roll /\ gate' = RollGate
           /\ UNCHANGED <<own, fence, human, where, body, starts, left>>

Next == Commit \/ Reserve \/ Clear \/ Reply \/ ReplyStart \/ ReplyEnd
        \/ Damage("gone") \/ Damage("forbidden") \/ Damage("limited") \/ Damage("server") \/ Lift
        \/ Fire \/ ResolveOk \/ ResolveMove \/ ResolveUnsaved \/ ResolveStuck \/ Authorize
        \/ Finish \/ Deliver \/ HeldEnds \/ Restart
Spec == /\ Init /\ [][Next]_vars /\ WF_vars(Lift) /\ WF_vars(ResolveOk) /\ WF_vars(ResolveMove)
        /\ WF_vars(ResolveStuck) /\ WF_vars(Authorize) /\ WF_vars(Finish) /\ WF_vars(Deliver)
        /\ WF_vars(HeldEnds) /\ WF_vars(ReplyStart) /\ WF_vars(ReplyEnd)

HumanSelectorKept == cleared \/ sel = "S"
HumanBoundaryKept == cleared \/ ~bound
HumanCanonicalKept == canon = "human"
HumanHostKept == judged = "herdr"
ResultInConversation == run = "posted" => (ctx <=> Kind = "visible")
BodyOnce == posts <= 1 /\ ~(posts = 1 /\ oPosts = 1)
HeldIsNotPosted == ~wrong
PostedIsNotFailed == (posts = 1 /\ run = "failed") => (IF RecoverDone = "none" THEN rec ELSE cut)
CutIsNotSucceeded == /\ cut => run # "posted"
                     /\ (RecoverDone = "none" /\ rec /\ Kind = "visible") => run # "posted"
NoRerun == starts <= 1
StartsOnlyPinned == (Kind = "visible" /\ run \in Live) => cur = pin
TransientNeverMoves == ~badMove
OneReplacement == made <= 1
FiredRunPublishes == [](run \in {"resolve", "checking"} => <>(run = "posted"))
StoredBodyPublishes == [](run = "terminal" => <>(posts = 1))
RunSettles == [](run \in {"resolve", "checking", "running"} => <>(run \in {"posted", "failed"}))
ReplyAnswered == [](reply = "queued" => <>(reply = "answered"))
=================================================================================
