--------------------------- MODULE AgyAcpSession ---------------------------
\* Person-driven antigravity channel over `agy acp` (design for #8339).
\* One channel, two person inputs, one AgentDesk restart, one agy exit, one stop, one clear,
\* one refused resume and one failed steer prompt. A person input that arrives while a prompt
\* is open is steered into that turn: it joins the turn, and the turn's one answer covers it.
\* A steer error of either kind (rejected before execution, or unknown outcome) never returns
\* the input to the queue: it stays in the turn, is never sent again, and the turn's one post
\* covers it with a notice.
\* The child runs in its own process group, so an AgentDesk restart can leave it orphaned;
\* boot sweeps that group before a new child is spawned.
\* A steered input's origin is written ahead into the turn's durable row, but the bridge's
\* in-memory copy learns it only at its next stream tick. A stop, /clear or restart can come
\* first, so the completion receipt merges the latest durable origins before it commits.
\* The platform kill calls (Unix group signals, Windows taskkill /T and the dcserver job
\* object) are outside the model: Kill and Crash stand for both, and process tests check them.
\* A forced stop (force-kill or session cleanup) records its intent before it publishes its
\* cancel, and ends the child even after a person's session/cancel went out or agy's answer
\* closed the turn first. Each child's record names its incarnation; a stopped child's
\* exit report reaches AgentDesk late, after the next child may have written its own record.
\* The ACP switch is read once at boot; a config reload changes only the live snapshot, so an
\* input never goes to `agy --print` while the channel's ACP child is up.
\* Output custody (spool -> writer -> Discord receipt) is abstracted to Settle; its
\* exactly-once delivery is checked by tui-o-writer/WriterAdoption (AgySpec).
EXTENDS Naturals, FiniteSets

CONSTANTS Lifetime,    \* "resident" | "per_turn"
          AttachMode,  \* "resume" | "load_gated" | "load_leak"
          SteerMode,   \* "steer" | "early_close" | "after_close" | "error_requeue" | "error_silent"
          BootMode,    \* "fail" | "rerun_sent"
          Watchdog,    \* TRUE | FALSE
          ClearMode,   \* "detach" | "keep"
          Fence,       \* TRUE: responses carry the child incarnation
          ReceiptMode, \* "merge": the receipt merges the durable origins | "memory"
          ForceMode,   \* "promote": a forced stop follows a sent cancel | "first_only" | "off"
          RecordMode,  \* "owner": an exit removes only its own record | "waiter" | "off"
          ForceOrder,  \* "intent_first": intent before the cancel | "cancel_first"
          PathPick     \* "boot" | "turn" | "off" | "model": check writes before first prompts

Inputs == 1..2
NoGen == 0
None == 0

VARIABLES running,     \* AgentDesk process is up
          proc,        \* "none" | "up" | "dead": the channel's agy acp child
          attached,    \* session generation the live child serves (0 = none)
          stored,      \* durable session generation for the channel (0 = none)
          nextGen,     \* next fresh session generation
          clearedGen,  \* highest generation retired by clear
          loading,     \* session/load replay still streaming
          st,          \* per input: "absent" | "queued" | "sent" | "done"
          sentCount,   \* accepted session/prompt writes per input
          turnOf,      \* per input: leader input of the turn it belongs to (0 = none)
          open,        \* inputs whose session/prompt has no response yet
          done,        \* per leader: durable terminal record of the turn
          outcome,     \* per leader: "none" | "answer" | "failure" | "cancelled"
          posts,       \* per input: terminal posts that cover it
          refusedIn,   \* per input: leader of the turn whose steer failed and re-queued it (mutant)
          cancelReq, cancelSent,
          zombie,      \* a killed child's late response is still in the pipe
          wrongDone,   \* a turn was ended by another child's response
          badSend,     \* a prompt went to a session retired by clear
          served,      \* the live child has received a prompt
          steerFailed, \* per input: its steer prompt ended with an error (either kind)
          noticed,     \* per input: the post that covered it carried the steer-error notice
          orphan,      \* a child from before the restart may still run in its own group
          clearedSent, \* per input: it had been sent when /clear ran
          settlerView, \* per input: the receipt writer's state already holds its origin
          receiptHas,  \* per input: the committed receipt names its origin
          merged,      \* per input: only the durable merge put it in the receipt
          forceReq,    \* a forced stop's intent is recorded and its child still runs
          forceAsked,  \* a forced stop was asked for and its child still runs
          intentDue,   \* cancel_first: the cancel is out, the intent not yet recorded
          recorded,    \* the latest spawned child's record is on disk
          curExit,     \* the latest child ended and its exit report has not arrived yet
          oldExits,    \* exit reports of earlier children that have not arrived yet
          cfgOn,       \* the config's agy_acp.enabled in the live snapshot
          pathAcp,     \* the path fixed at this boot is ACP
          reloadLeft,  \* budget for one config reload that turns the switch off
          switched,    \* an input went to `agy --print` while the ACP child was up
          crashLeft, dieLeft, stopLeft, clearLeft, refuseLeft, steerFailLeft, forceLeft,
          modelPhase,  \* per input: "none" | "pending" | "confirmed" | "refused" | "broken" | "cancelled"
          lateModel,   \* response classes discarded at the model write boundary
          modelReq,    \* per input: its model write's [id, inc] (NoReq before the write)
          confirmedBy, \* per input: the [id, inc] of the reply that confirmed it
          pendingModel, \* model writes still awaiting their reply on the live child
          modelReplies, \* replies agy wrote and the actor has not read; each arrives once, later
          childInc,    \* incarnation of the latest spawned child
          childWrites, \* request ids the latest child has used
          http,        \* explicit cancel state in HttpInit and HttpNext
          nativePrompt

vars == <<running, proc, attached, stored, nextGen, clearedGen, loading, st, sentCount, turnOf,
          open, done, outcome, posts, refusedIn, cancelReq, cancelSent, zombie, wrongDone,
          badSend, served, steerFailed, noticed, orphan, clearedSent, settlerView, receiptHas,
          merged, forceReq, forceAsked, intentDue, recorded, curExit, oldExits, crashLeft, dieLeft, stopLeft, clearLeft,
          refuseLeft, steerFailLeft, forceLeft, cfgOn, pathAcp, reloadLeft, switched,
          modelPhase, lateModel, modelReq, confirmedBy, pendingModel, modelReplies, childInc,
          childWrites>>

\* The turn path's variables: the model write state stays out of its fairness subscripts.
coreVars == <<running, proc, attached, stored, nextGen, clearedGen, loading, st, sentCount, turnOf,
              open, done, outcome, posts, refusedIn, cancelReq, cancelSent, zombie, wrongDone,
              badSend, served, steerFailed, noticed, orphan, clearedSent, settlerView, receiptHas,
              merged, forceReq, forceAsked, intentDue, recorded, curExit, oldExits, crashLeft,
              dieLeft, stopLeft, clearLeft, refuseLeft, steerFailLeft, forceLeft, cfgOn, pathAcp,
              reloadLeft, switched>>
modelVars == <<modelPhase, lateModel, modelReq, confirmedBy, pendingModel, modelReplies,
               childInc, childWrites>>
NoReq == [id |-> 0, inc |-> 0]

Queued == {i \in Inputs : st[i] = "queued"}
Min(S) == CHOOSE x \in S : \A y \in S : x <= y
Max2(a, b) == IF a >= b THEN a ELSE b
Members(L) == {i \in Inputs : turnOf[i] = L}
Leaders == {L \in Inputs : turnOf[L] = L}
Active == {L \in Leaders : ~done[L]}
Closing == {L \in Leaders : done[L] /\ posts[L] = 0}
\* Turns with an open prompt after `o` replaces `open`, given membership `t`.
OpenTurns(o, t) == {t[i] : i \in o}

sessionVars == <<attached, stored, nextGen, clearedGen, loading>>
budgetVars == <<crashLeft, dieLeft, stopLeft, clearLeft, refuseLeft, steerFailLeft, forceLeft>>
receiptVars == <<settlerView, receiptHas, merged>>
childVars == <<forceReq, forceAsked, intentDue, recorded, curExit, oldExits>>
pathVars == <<cfgOn, pathAcp, reloadLeft, switched>>
extraVars == <<steerFailed, noticed, orphan, clearedSent, receiptVars, childVars, pathVars>>
\* The path a queued input takes: fixed at boot, or (mutant) the live switch at every input.
UsesAcp == IF PathPick = "turn" THEN cfgOn ELSE pathAcp

InitBase ==
    /\ running = TRUE /\ proc = "none" /\ attached = NoGen /\ stored = NoGen /\ nextGen = 1
    /\ clearedGen = 0 /\ loading = FALSE
    /\ st = [i \in Inputs |-> "absent"] /\ sentCount = [i \in Inputs |-> 0]
    /\ turnOf = [i \in Inputs |-> None] /\ open = {}
    /\ done = [i \in Inputs |-> FALSE] /\ outcome = [i \in Inputs |-> "none"]
    /\ posts = [i \in Inputs |-> 0] /\ refusedIn = [i \in Inputs |-> None]
    /\ cancelReq = FALSE /\ cancelSent = FALSE /\ zombie = FALSE
    /\ wrongDone = FALSE /\ badSend = FALSE /\ served = FALSE
    /\ crashLeft = 1 /\ dieLeft = 1 /\ stopLeft = 1 /\ clearLeft = 1 /\ refuseLeft = 1
    /\ steerFailLeft = 1
    /\ steerFailed = [i \in Inputs |-> FALSE] /\ noticed = [i \in Inputs |-> FALSE]
    /\ orphan = FALSE /\ clearedSent = [i \in Inputs |-> FALSE]
    /\ settlerView = [i \in Inputs |-> FALSE] /\ receiptHas = [i \in Inputs |-> FALSE]
    /\ merged = [i \in Inputs |-> FALSE]
    /\ forceReq = FALSE /\ forceAsked = FALSE /\ intentDue = FALSE /\ recorded = FALSE /\ curExit = FALSE /\ oldExits = 0 /\ forceLeft = 1
    /\ cfgOn = TRUE /\ pathAcp = TRUE /\ switched = FALSE
    /\ reloadLeft = IF PathPick = "off" THEN 0 ELSE 1
    /\ modelPhase = [i \in Inputs |-> "none"] /\ lateModel = {}
    /\ modelReq = [i \in Inputs |-> NoReq] /\ confirmedBy = [i \in Inputs |-> NoReq]
    /\ pendingModel = {} /\ modelReplies = {} /\ childInc = 0 /\ childWrites = 0

Init == InitBase /\ http = 0 /\ nativePrompt = 0

\* A person posts in Discord (or an authenticated iMessage arrives); the mailbox keeps it.
Arrive(i) ==
    /\ st[i] = "absent" /\ IF i = 1 THEN TRUE ELSE st[i - 1] # "absent"
    /\ st' = [st EXCEPT ![i] = "queued"]
    /\ UNCHANGED <<running, proc, sessionVars, sentCount, turnOf, open, done, outcome, posts,
                   refusedIn, cancelReq, cancelSent, zombie, wrongDone, badSend, served, budgetVars, extraVars>>

\* src/services/agy_acp/mod.rs actor_for: the first ACP input of a destination starts its child.
Spawn ==
    /\ running /\ proc # "up" /\ Queued # {} /\ ~orphan /\ UsesAcp
    /\ proc' = "up" /\ served' = FALSE /\ attached' = NoGen /\ loading' = FALSE
    /\ recorded' = TRUE /\ curExit' = FALSE /\ oldExits' = oldExits + (IF curExit THEN 1 ELSE 0)
    /\ UNCHANGED <<running, stored, nextGen, clearedGen, st, sentCount, turnOf, open, done,
                   outcome, posts, refusedIn, cancelReq, cancelSent, zombie, wrongDone, badSend,
                   budgetVars, steerFailed, noticed, orphan, clearedSent, receiptVars, forceReq,
                   forceAsked, intentDue, pathVars>>

CreateSession ==
    /\ running /\ proc = "up" /\ attached = NoGen /\ nextGen <= 3
    /\ attached' = nextGen /\ stored' = nextGen /\ nextGen' = nextGen + 1
    /\ UNCHANGED <<running, proc, clearedGen, loading, st, sentCount, turnOf, open, done, outcome,
                   posts, refusedIn, cancelReq, cancelSent, zombie, wrongDone, badSend, served,
                   budgetVars, extraVars>>

NewSession == stored = NoGen /\ CreateSession

\* session/resume (or session/load) of the stored id.
Reattach ==
    /\ running /\ proc = "up" /\ attached = NoGen /\ stored # NoGen
    /\ attached' = stored /\ loading' = (AttachMode # "resume")
    /\ UNCHANGED <<running, proc, stored, nextGen, clearedGen, st, sentCount, turnOf, open, done,
                   outcome, posts, refusedIn, cancelReq, cancelSent, zombie, wrongDone, badSend,
                   served, budgetVars, extraVars>>

\* agy no longer knows the stored id: a new session starts (with a context-loss notice).
ReattachRefused ==
    /\ running /\ proc = "up" /\ attached = NoGen /\ stored # NoGen /\ nextGen <= 3
    /\ refuseLeft > 0 /\ refuseLeft' = refuseLeft - 1
    /\ attached' = nextGen /\ stored' = nextGen /\ nextGen' = nextGen + 1
    /\ UNCHANGED <<running, proc, clearedGen, loading, st, sentCount, turnOf, open, done, outcome,
                   posts, refusedIn, cancelReq, cancelSent, zombie, wrongDone, badSend, served,
                   crashLeft, dieLeft, stopLeft, clearLeft, steerFailLeft, forceLeft, extraVars>>

\* session/load replays an old answer as session/update before it responds.
ReplayOld(i) ==
    /\ running /\ loading /\ posts[i] = 1 /\ open = {}
    /\ posts' = IF AttachMode = "load_leak" THEN [posts EXCEPT ![i] = posts[i] + 1] ELSE posts
    /\ UNCHANGED <<running, proc, sessionVars, st, sentCount, turnOf, open, done, outcome,
                   refusedIn, cancelReq, cancelSent, zombie, wrongDone, badSend, served, budgetVars, extraVars>>

LoadAnswered ==
    /\ running /\ loading /\ loading' = FALSE
    /\ UNCHANGED <<running, proc, attached, stored, nextGen, clearedGen, st, sentCount, turnOf,
                   open, done, outcome, posts, refusedIn, cancelReq, cancelSent, zombie,
                   wrongDone, badSend, served, budgetVars, extraVars>>

\* The next queued input is written as session/prompt after its durable record (the turn's
\* origin list). While the open turn still has a prompt pending it steers that turn; otherwise
\* it leads a new turn once no prompt is open. The mutant's re-queued steer avoids its old turn.
\* The confirming reply answered this input's own write on the live child.
ModelReady(i) ==
    /\ modelPhase[i] = "confirmed"
    /\ Fence => confirmedBy[i] = modelReq[i] /\ modelReq[i].inc = childInc

JoinTarget ==
    IF SteerMode = "after_close" /\ Active = {} THEN Closing ELSE Active
SendPrompt ==
    /\ running /\ proc = "up" /\ attached # NoGen /\ ~loading /\ Queued # {} /\ ~cancelReq
    /\ UsesAcp
    /\ ~forceReq
    /\ LET i == Min(Queued)
           target == JoinTarget \ {refusedIn[i]}
           steer == target # {} /\ (SteerMode = "after_close" \/ open # {})
       IN /\ (PathPick # "model" \/ steer \/ ModelReady(i))
          /\ IF steer
               THEN /\ \E L \in target : turnOf' = [turnOf EXCEPT ![i] = L]
                    /\ done' = done
               ELSE /\ open = {}
                    /\ turnOf' = [turnOf EXCEPT ![i] = i]
                    /\ done' = [done EXCEPT ![i] = FALSE]
          /\ st' = [st EXCEPT ![i] = "sent"]
          /\ sentCount' = [sentCount EXCEPT ![i] = sentCount[i] + 1]
          /\ open' = open \cup {i}
          /\ badSend' = (badSend \/ attached <= clearedGen)
          /\ settlerView' = [settlerView EXCEPT ![i] = ~steer]
    /\ served' = TRUE
    /\ UNCHANGED <<running, proc, sessionVars, outcome, posts, refusedIn, cancelReq, cancelSent,
                   zombie, wrongDone, budgetVars, steerFailed, noticed, orphan, clearedSent,
                   receiptHas, merged, childVars, pathVars, modelVars>>

\* The bridge's stream tick reads the durable row and learns a steered origin. Not fair: a
\* stop, /clear or restart may come before it.
StreamTick(i) ==
    /\ running /\ turnOf[i] # None /\ ~settlerView[i] /\ posts[i] = 0
    /\ settlerView' = [settlerView EXCEPT ![i] = TRUE]
    /\ UNCHANGED <<running, proc, sessionVars, st, sentCount, turnOf, open, done, outcome, posts,
                   refusedIn, cancelReq, cancelSent, zombie, wrongDone, badSend, served,
                   budgetVars, steerFailed, noticed, orphan, clearedSent, receiptHas, merged,
                   childVars, pathVars>>

EndCancel(o) == IF o = {} THEN FALSE ELSE cancelReq
EndCancelSent(o) == IF o = {} THEN FALSE ELSE cancelSent
Finish(L, ends, kind) ==
    /\ done' = IF ends THEN [done EXCEPT ![L] = TRUE] ELSE done
    /\ outcome' = IF ends /\ ~done[L]
                    THEN [outcome EXCEPT ![L] = IF cancelSent THEN "cancelled" ELSE kind]
                    ELSE outcome

\* agy answers the oldest open prompt; a steered earlier prompt gets end_turn while the newer
\* one carries the turn on. The turn ends only when none of its prompts is still open.
Respond(kind) ==
    /\ running /\ proc = "up" /\ open # {}
    /\ LET i == Min(open)
           L == turnOf[i]
           rest == open \ {i}
           ends == SteerMode = "early_close" \/ L \notin OpenTurns(rest, turnOf)
       IN /\ open' = rest
          /\ Finish(L, ends, kind)
          /\ cancelReq' = EndCancel(rest) /\ cancelSent' = EndCancelSent(rest)
    /\ UNCHANGED <<running, proc, sessionVars, st, sentCount, turnOf, posts, refusedIn, zombie,
                   wrongDone, badSend, served, budgetVars, steerFailed, noticed, orphan,
                   clearedSent, receiptVars, childVars, pathVars>>

AgyResponds == Respond("answer")

\* The steer prompt fails: rejected before execution, or an unknown outcome (internal error,
\* request aborted, any other code, deadline or lost pipe after the write). Either way the
\* input stays in the turn, is never sent again, and the turn's post covers it with a notice
\* (the mutant re-queues it).
SteerErrored ==
    /\ running /\ proc = "up" /\ steerFailLeft > 0
    /\ \E i \in open :
        /\ turnOf[i] # i
        /\ LET L == turnOf[i]
               rest == open \ {i}
               requeue == SteerMode = "error_requeue"
               t2 == IF requeue THEN [turnOf EXCEPT ![i] = None] ELSE turnOf
           IN /\ open' = rest
              /\ turnOf' = t2
              /\ st' = IF requeue THEN [st EXCEPT ![i] = "queued"] ELSE st
              /\ refusedIn' = IF requeue THEN [refusedIn EXCEPT ![i] = L] ELSE refusedIn
              /\ steerFailed' = IF requeue THEN steerFailed ELSE [steerFailed EXCEPT ![i] = TRUE]
              /\ Finish(L, L \notin OpenTurns(rest, t2), "answer")
              /\ cancelReq' = EndCancel(rest) /\ cancelSent' = EndCancelSent(rest)
    /\ steerFailLeft' = steerFailLeft - 1
    /\ UNCHANGED <<running, proc, sessionVars, sentCount, posts, zombie, wrongDone, badSend,
                   served, noticed, orphan, clearedSent, receiptVars, crashLeft, dieLeft, stopLeft,
                   clearLeft, refuseLeft, forceLeft, childVars, pathVars>>

\* Close every turn that still has an open prompt with the given outcome.
FailOpenTurns(kind) ==
    LET hit == OpenTurns(open, turnOf) IN
    /\ done' = [L \in Inputs |-> done[L] \/ L \in hit]
    /\ outcome' = [L \in Inputs |-> IF L \in hit /\ ~done[L] THEN kind ELSE outcome[L]]

\* The child exits on its own; stdout EOF fails every open prompt (a turn being cancelled ends
\* as cancelled).
AgyDies ==
    /\ running /\ proc = "up" /\ dieLeft > 0
    /\ proc' = "dead" /\ attached' = NoGen /\ loading' = FALSE /\ dieLeft' = dieLeft - 1
    /\ FailOpenTurns(IF cancelSent THEN "cancelled" ELSE "failure") /\ open' = {}
    /\ cancelReq' = FALSE /\ cancelSent' = FALSE /\ forceReq' = FALSE
    /\ forceAsked' = FALSE /\ curExit' = (RecordMode # "off")
    /\ UNCHANGED <<running, stored, nextGen, clearedGen, st, sentCount, turnOf, posts, refusedIn,
                   zombie, wrongDone, badSend, served, crashLeft, stopLeft, clearLeft, refuseLeft,
                   steerFailLeft, forceLeft, steerFailed, noticed, orphan, clearedSent,
                   receiptVars, intentDue, recorded, oldExits, pathVars>>

CancelDeadline ==
    /\ Watchdog /\ running /\ proc = "up" /\ open # {} /\ cancelSent
    /\ proc' = "dead" /\ attached' = NoGen /\ loading' = FALSE /\ zombie' = TRUE
    /\ FailOpenTurns("cancelled") /\ open' = {}
    /\ cancelReq' = FALSE /\ cancelSent' = FALSE /\ forceReq' = FALSE
    /\ forceAsked' = FALSE /\ curExit' = (RecordMode # "off")
    /\ UNCHANGED <<running, stored, nextGen, clearedGen, st, sentCount, turnOf, posts, refusedIn,
                   wrongDone, badSend, served, budgetVars, steerFailed, noticed, orphan,
                   clearedSent, receiptVars, intentDue, recorded, oldExits, pathVars>>

\* The killed child's buffered response is read after a new prompt is open.
ZombieResponse ==
    /\ running /\ zombie /\ zombie' = FALSE
    /\ IF ~Fence /\ open # {}
         THEN LET j == Min(open)
                  rest == open \ {j}
              IN /\ open' = rest
                 /\ Finish(turnOf[j], turnOf[j] \notin OpenTurns(rest, turnOf), "answer")
                 /\ wrongDone' = TRUE
         ELSE UNCHANGED <<open, done, outcome, wrongDone, pathVars>>
    /\ UNCHANGED <<running, proc, sessionVars, st, sentCount, turnOf, posts, refusedIn, cancelReq,
                   cancelSent, badSend, served, budgetVars, extraVars>>

UserStop ==
    /\ running /\ open # {} /\ stopLeft > 0 /\ ~cancelReq
    /\ cancelReq' = TRUE /\ stopLeft' = stopLeft - 1
    /\ UNCHANGED <<running, proc, sessionVars, st, sentCount, turnOf, open, done, outcome, posts,
                   refusedIn, cancelSent, zombie, wrongDone, badSend, served, crashLeft, dieLeft,
                   clearLeft, refuseLeft, steerFailLeft, forceLeft, extraVars>>

\* A force-kill or session cleanup of the channel's turn; it may follow a person's stop. Its
\* intent is recorded before its cancel is published (the mutant publishes the cancel first).
ForceStop ==
    /\ ForceMode # "off" /\ running /\ open # {} /\ forceLeft > 0 /\ ~forceAsked
    /\ forceReq' = (ForceOrder = "intent_first") /\ intentDue' = (ForceOrder = "cancel_first")
    /\ forceAsked' = TRUE /\ cancelReq' = TRUE /\ forceLeft' = forceLeft - 1
    /\ UNCHANGED <<running, proc, sessionVars, st, sentCount, turnOf, open, done, outcome, posts,
                   refusedIn, cancelSent, zombie, wrongDone, badSend, served, crashLeft, dieLeft,
                   stopLeft, clearLeft, refuseLeft, steerFailLeft, steerFailed, noticed, orphan,
                   clearedSent, receiptVars, recorded, curExit, oldExits, pathVars>>

\* cancel_first: the intent lands only after the cancel; a turn that agy's answer already
\* closed has no drive left to read it, so its child keeps running.
ForceIntent ==
    /\ running /\ intentDue /\ intentDue' = FALSE /\ forceReq' = (open # {})
    /\ UNCHANGED <<running, proc, sessionVars, st, sentCount, turnOf, open, done, outcome, posts,
                   refusedIn, cancelReq, cancelSent, zombie, wrongDone, badSend, served,
                   budgetVars, steerFailed, noticed, orphan, clearedSent, receiptVars, forceAsked,
                   recorded, curExit, oldExits, pathVars>>

\* The turn sends Terminate: the child's own group is killed and its open turns end cancelled,
\* also after agy's answer closed the turn. The mutant sends it only when no session/cancel
\* went out first.
SendTerminate ==
    /\ running /\ proc = "up" /\ forceReq
    /\ ForceMode = "promote" \/ ~cancelSent
    /\ proc' = "dead" /\ attached' = NoGen /\ loading' = FALSE /\ zombie' = TRUE
    /\ FailOpenTurns("cancelled") /\ open' = {}
    /\ cancelReq' = FALSE /\ cancelSent' = FALSE /\ forceReq' = FALSE
    /\ forceAsked' = FALSE /\ curExit' = (RecordMode # "off")
    /\ UNCHANGED <<running, stored, nextGen, clearedGen, st, sentCount, turnOf, posts, refusedIn,
                   wrongDone, badSend, served, budgetVars, steerFailed, noticed, orphan,
                   clearedSent, receiptVars, intentDue, recorded, oldExits, pathVars>>

\* A stopped child's exit report: the record goes only if it is that child's (the mutant removes
\* whatever record is on disk). A report from an earlier child arrives after the next spawn.
ExitReported(latest) ==
    /\ running /\ IF latest THEN curExit ELSE oldExits > 0
    /\ curExit' = (curExit /\ ~latest) /\ oldExits' = IF latest THEN oldExits ELSE oldExits - 1
    /\ recorded' = (recorded /\ ~latest /\ RecordMode = "owner")
    /\ UNCHANGED <<running, proc, sessionVars, st, sentCount, turnOf, open, done, outcome, posts,
                   refusedIn, cancelReq, cancelSent, zombie, wrongDone, badSend, served,
                   budgetVars, steerFailed, noticed, orphan, clearedSent, receiptVars, forceReq,
                   forceAsked, intentDue, pathVars>>

SendCancel ==
    /\ running /\ proc = "up" /\ cancelReq /\ ~cancelSent /\ open # {}
    /\ cancelSent' = TRUE
    /\ UNCHANGED <<running, proc, sessionVars, st, sentCount, turnOf, open, done, outcome, posts,
                   refusedIn, cancelReq, zombie, wrongDone, badSend, served, budgetVars, extraVars>>

\* /clear retires the stored session; a running turn is stopped like !stop. Inputs already sent
\* stay members of their turn: its cancel or failure post covers them, also when a steer error
\* arrives after the clear.
Clear ==
    /\ running /\ clearLeft > 0 /\ clearLeft' = clearLeft - 1
    /\ clearedGen' = Max2(clearedGen, Max2(stored, attached))
    /\ stored' = NoGen
    /\ attached' = IF ClearMode = "detach" THEN NoGen ELSE attached
    /\ cancelReq' = (open # {})
    /\ clearedSent' = [i \in Inputs |-> clearedSent[i] \/ st[i] = "sent"]
    /\ UNCHANGED <<running, proc, nextGen, loading, st, sentCount, turnOf, open, done, outcome,
                   posts, refusedIn, cancelSent, zombie, wrongDone, badSend, served, crashLeft,
                   dieLeft, stopLeft, refuseLeft, steerFailLeft, forceLeft, steerFailed, noticed,
                   orphan, receiptVars, childVars, pathVars>>

\* One-turn lifetime: the child is closed after its last prompt settles.
CloseAfterTurn ==
    /\ Lifetime = "per_turn" /\ running /\ proc = "up" /\ open = {} /\ attached # NoGen /\ served
    /\ proc' = "none" /\ attached' = NoGen /\ curExit' = (RecordMode # "off")
    /\ forceReq' = FALSE /\ forceAsked' = FALSE
    /\ UNCHANGED <<running, stored, nextGen, clearedGen, loading, st, sentCount, turnOf, open, done,
                   outcome, posts, refusedIn, cancelReq, cancelSent, zombie, wrongDone, badSend,
                   served, budgetVars, steerFailed, noticed, orphan, clearedSent, receiptVars,
                   intentDue, recorded, oldExits, pathVars>>

\* The writer posts the turn's recorded disposition once; that post covers every member, and
\* carries one notice line for each member whose steer failed (the mutant leaves it out). The
\* receipt commits with it: the writer's own origins merged with the turn's durable row (the
\* mutant uses only the writer's in-memory origins).
Settle(L) ==
    /\ running /\ L \in Leaders /\ done[L] /\ posts[L] = 0
    /\ posts' = [i \in Inputs |-> IF turnOf[i] = L THEN posts[i] + 1 ELSE posts[i]]
    /\ st' = [i \in Inputs |-> IF turnOf[i] = L THEN "done" ELSE st[i]]
    /\ noticed' = [i \in Inputs |->
                     IF turnOf[i] = L /\ SteerMode # "error_silent" THEN steerFailed[i]
                     ELSE noticed[i]]
    /\ receiptHas' = [i \in Inputs |->
                        IF turnOf[i] = L THEN ReceiptMode = "merge" \/ settlerView[i]
                        ELSE receiptHas[i]]
    /\ merged' = [i \in Inputs |->
                    IF turnOf[i] = L THEN ReceiptMode = "merge" /\ ~settlerView[i]
                    ELSE merged[i]]
    /\ UNCHANGED <<running, proc, sessionVars, sentCount, turnOf, open, done, outcome, refusedIn,
                   cancelReq, cancelSent, zombie, wrongDone, badSend, served, budgetVars,
                   steerFailed, orphan, clearedSent, settlerView, childVars, pathVars>>

\* AgentDesk restart: memory is lost. The child has its own process group, so it may outlive
\* AgentDesk as an orphan until boot sweeps it.
Crash ==
    /\ running /\ crashLeft > 0
    /\ running' = FALSE /\ crashLeft' = crashLeft - 1
    /\ proc' = IF proc = "up" THEN "dead" ELSE proc
    /\ attached' = NoGen /\ loading' = FALSE /\ open' = {} /\ zombie' = FALSE
    /\ cancelReq' = FALSE /\ cancelSent' = FALSE /\ forceReq' = FALSE
    /\ forceAsked' = FALSE /\ intentDue' = FALSE /\ curExit' = FALSE /\ oldExits' = 0
    /\ orphan' = (proc = "up") /\ settlerView' = [i \in Inputs |-> FALSE]
    /\ UNCHANGED <<stored, nextGen, clearedGen, st, sentCount, turnOf, done, outcome, posts,
                   refusedIn, wrongDone, badSend, served, dieLeft, stopLeft, clearLeft, refuseLeft,
                   steerFailLeft, forceLeft, steerFailed, noticed, clearedSent, receiptHas, merged,
                   recorded, pathVars>>

\* Boot sweeps the recorded child group of the previous AgentDesk before any new spawn.
SweepOrphan ==
    /\ running /\ orphan /\ orphan' = FALSE /\ recorded' = FALSE
    /\ UNCHANGED <<running, proc, sessionVars, st, sentCount, turnOf, open, done, outcome, posts,
                   refusedIn, cancelReq, cancelSent, zombie, wrongDone, badSend, served,
                   steerFailed, noticed, clearedSent, receiptVars, budgetVars, forceReq, forceAsked,
                   intentDue, curExit, oldExits, pathVars>>

\* Boot: a turn with written prompts and no terminal record is failed with a notice (the mutant
\* re-queues its inputs and writes them again). Boot settles from the durable row, so its view
\* holds every member's origin.
Boot ==
    /\ ~running /\ running' = TRUE
    /\ IF BootMode = "rerun_sent"
         THEN /\ st' = [i \in Inputs |-> IF turnOf[i] \in Active THEN "queued" ELSE st[i]]
              /\ turnOf' = [i \in Inputs |-> IF turnOf[i] \in Active THEN None ELSE turnOf[i]]
              /\ UNCHANGED <<done, outcome>>
         ELSE /\ done' = [L \in Inputs |-> done[L] \/ L \in Active]
              /\ outcome' = [L \in Inputs |-> IF L \in Active THEN "failure" ELSE outcome[L]]
              /\ UNCHANGED <<st, turnOf>>
    /\ settlerView' = [i \in Inputs |-> turnOf[i] # None]
    /\ pathAcp' = cfgOn
    /\ UNCHANGED <<proc, sessionVars, sentCount, open, posts, refusedIn, cancelReq, cancelSent,
                   zombie, wrongDone, badSend, served, budgetVars, steerFailed, noticed, orphan,
                   clearedSent, receiptHas, merged, childVars, cfgOn, reloadLeft, switched>>

\* src/config_live_reload.rs:146 reload_from_path: a reload turns the switch off. It replaces the
\* live snapshot only; agy_acp is a restart field, so the path fixed at boot stays.
Reload ==
    /\ running /\ reloadLeft > 0 /\ reloadLeft' = 0 /\ cfgOn' = FALSE
    /\ UNCHANGED <<running, proc, sessionVars, st, sentCount, turnOf, open, done, outcome, posts,
                   refusedIn, cancelReq, cancelSent, zombie, wrongDone, badSend, served,
                   budgetVars, steerFailed, noticed, orphan, clearedSent, receiptVars, childVars,
                   pathAcp, switched>>

\* stream_json_turn.rs execute_request `-p` branch: an input not on the ACP path runs as its own
\* `agy --print` turn. With the ACP child still up, the channel would run on two paths.
PrintTurn ==
    /\ running /\ ~UsesAcp /\ Queued # {} /\ Active = {}
    /\ LET i == Min(Queued)
       IN /\ st' = [st EXCEPT ![i] = "sent"]
          /\ turnOf' = [turnOf EXCEPT ![i] = i]
          /\ done' = [done EXCEPT ![i] = TRUE]
          /\ outcome' = [outcome EXCEPT ![i] = "answer"]
          /\ settlerView' = [settlerView EXCEPT ![i] = TRUE]
    /\ switched' = (switched \/ proc = "up")
    /\ UNCHANGED <<running, proc, sessionVars, sentCount, open, posts, refusedIn, cancelReq,
                   cancelSent, zombie, wrongDone, badSend, served, budgetVars, steerFailed, noticed,
                   orphan, clearedSent, receiptHas, merged, childVars, cfgOn, pathAcp, reloadLeft>>

AllSettled == \A i \in Inputs : st[i] = "done"
Rest == AllSettled /\ UNCHANGED vars

CoreNext ==
    \/ \E i \in Inputs : Arrive(i) \/ ReplayOld(i) \/ Settle(i) \/ StreamTick(i)
    \/ Spawn \/ NewSession \/ Reattach \/ ReattachRefused \/ LoadAnswered
    \/ AgyResponds \/ SteerErrored \/ AgyDies \/ CancelDeadline \/ ZombieResponse
    \/ UserStop \/ SendCancel \/ Clear \/ CloseAfterTurn \/ Crash \/ SweepOrphan \/ Boot \/ Rest
    \/ ForceStop \/ ForceIntent \/ SendTerminate \/ \E latest \in BOOLEAN : ExitReported(latest)
    \/ Reload \/ PrintTurn

Next == (SendPrompt \/ (CoreNext /\ UNCHANGED modelVars)) /\ UNCHANGED <<http, nativePrompt>>

Fairness ==
    /\ WF_coreVars(Spawn) /\ WF_coreVars(NewSession) /\ WF_coreVars(Reattach) /\ WF_coreVars(LoadAnswered)
    /\ WF_coreVars(SendPrompt) /\ WF_coreVars(SendCancel) /\ WF_coreVars(CancelDeadline)
    /\ WF_coreVars(ZombieResponse) /\ WF_coreVars(Boot) /\ WF_coreVars(CloseAfterTurn)
    /\ WF_coreVars(SweepOrphan) /\ WF_coreVars(SendTerminate) /\ WF_coreVars(ForceIntent)
    /\ WF_coreVars(PrintTurn)
    /\ \A i \in Inputs : WF_coreVars(Settle(i))

Spec == Init /\ [][Next]_<<vars, http, nativePrompt>> /\ Fairness

\* First prompts with an explicit selection requiring a write. Two inputs model both a
\* fresh session and the next turn on its resident child. Each child numbers its requests
\* from 1, so a write's id alone repeats across children; a reply carries the id and the
\* incarnation of the child that wrote it. agy answers each write once, with one of three
\* replies: the model applied, an error (the model stays), or a broken reply (no or empty
\* configOptions, or a current value that is not the requested model). The actor reads each
\* reply line once. With Fence it keys pending writes by (incarnation, id), drops them when
\* the child stops, and acts on a reply only for its own pending write; without Fence
\* (mutant) any applied reply confirms the pending write.
\*
\* Entry point                                            | Code
\* Human ACP dispatch carries the channel model           | src/services/discord/router/message_handler/provider_dispatch/stream_json_turn.rs:202,218,254,260
\* Recorded `-p`, routine and plain `-p` bypass the actor | src/services/discord/router/message_handler/provider_dispatch/stream_json_turn.rs:220,226,233
\* Switch off or ineligible turn bypasses the actor       | src/services/discord/router/message_handler/provider_dispatch/stream_json_turn.rs:238,243
\* Actor request starts the turn                          | src/services/agy_acp/mod.rs:72,97,112 and src/services/agy_acp/actor.rs:197,235
\* ModelSpawn: a new child is a new incarnation           | src/services/agy_acp/actor.rs:261
\* Fresh session caches setup options                     | src/services/agy_acp/actor.rs:380
\* Resident session uses its cached options               | src/services/agy_acp/actor.rs:235
\* Live config update refreshes the cache                 | src/services/agy_acp/actor.rs:320
\* Default or already-current model prompts at once       | src/services/agy_acp/model.rs:27,36 and src/services/agy_acp/actor.rs:454
\* RequestModel validates and writes the value            | src/services/agy_acp/model.rs:22,30,58 and src/services/agy_acp/actor.rs:439,452
\* Reply read once by (incarnation, id)                   | src/services/agy_acp/actor.rs:209,310
\* Reply of a turn that no longer owns it ignored         | src/services/agy_acp/actor.rs:389
\* ConfirmModel: applied reply, then SendPrompt           | src/services/agy_acp/actor.rs:390,403 and src/services/agy_acp/model.rs:47
\* RejectModel: error reply keeps the child               | src/services/agy_acp/actor.rs:411,435
\* UnavailableModel: refused before any write             | src/services/agy_acp/model.rs:30 and src/services/agy_acp/actor.rs:455,435
\* BrokenModel: no, empty or unapplied options            | src/services/agy_acp/actor.rs:401,406,428
\* CancelModel: pending write stops the child             | src/services/agy_acp/actor.rs:198,199,489,509,518
\* DiscardModelReply: other incarnation or id             | src/services/agy_acp/actor.rs:209,216,310,519
\* Turn failure reaches the channel                       | src/services/agy_acp/turn.rs:159
\* SendPrompt writes the input                            | src/services/agy_acp/actor.rs:459,484
ModelInput(i) ==
    /\ proc = "up" /\ attached # NoGen /\ open = {} /\ Queued # {}
    /\ i = Min(Queued)

ModelSpawn ==
    /\ Spawn
    /\ childInc' = childInc + 1 /\ childWrites' = 0
    /\ UNCHANGED <<modelPhase, lateModel, modelReq, confirmedBy, pendingModel, modelReplies>>

RequestModel(i) ==
    /\ ModelInput(i) /\ modelPhase[i] = "none"
    /\ LET req == [id |-> childWrites + 1, inc |-> childInc]
       IN /\ modelReq' = [modelReq EXCEPT ![i] = req]
          /\ pendingModel' = pendingModel \cup {req}
          /\ \E kind \in {"applied", "error", "broken"} :
                 modelReplies' = modelReplies \cup {[id |-> req.id, inc |-> req.inc, kind |-> kind]}
    /\ childWrites' = childWrites + 1
    /\ modelPhase' = [modelPhase EXCEPT ![i] = "pending"]
    /\ UNCHANGED <<running, proc, sessionVars, st, sentCount, turnOf, open, done, outcome,
                   posts, refusedIn, cancelReq, cancelSent, zombie, wrongDone, badSend, served,
                   budgetVars, extraVars, lateModel, confirmedBy, childInc>>

Key(r) == [id |-> r.id, inc |-> r.inc]
\* The actor holds the reply's (incarnation, id) as this input's pending write.
OwnReply(i, r) == Key(r) = modelReq[i] /\ Key(r) \in pendingModel /\ r.inc = childInc
\* Reading a reply removes it from the pipe and its id from the pending writes.
Read(r) ==
    /\ modelReplies' = modelReplies \ {r}
    /\ pendingModel' = pendingModel \ {Key(r)}

ConfirmModel(i, r) ==
    /\ ModelInput(i) /\ modelPhase[i] = "pending"
    /\ r \in modelReplies /\ r.kind = "applied"
    /\ Fence => OwnReply(i, r)
    /\ Read(r)
    /\ modelPhase' = [modelPhase EXCEPT ![i] = "confirmed"]
    /\ confirmedBy' = [confirmedBy EXCEPT ![i] = Key(r)]
    /\ UNCHANGED <<running, proc, sessionVars, st, sentCount, turnOf, open, done, outcome,
                   posts, refusedIn, cancelReq, cancelSent, zombie, wrongDone, badSend, served,
                   budgetVars, extraVars, lateModel, modelReq, childInc, childWrites>>

\* The input's turn ends with a failure (or a cancel); it is never prompted.
EndTurn(i, result) ==
    /\ st' = [st EXCEPT ![i] = "sent"] /\ turnOf' = [turnOf EXCEPT ![i] = i]
    /\ done' = [done EXCEPT ![i] = TRUE] /\ settlerView' = [settlerView EXCEPT ![i] = TRUE]
    /\ outcome' = [outcome EXCEPT ![i] = result]

\* A model refused before any write, or an error reply that left it unchanged, ends only its
\* turn; the resident child, its session and its option cache stay for the next input.
Refuse(i) ==
    /\ modelPhase' = [modelPhase EXCEPT ![i] = "refused"]
    /\ EndTurn(i, "failure")
    /\ UNCHANGED <<running, proc, sessionVars, sentCount, open, posts, refusedIn,
                   cancelReq, cancelSent, zombie, wrongDone, badSend, served, budgetVars,
                   steerFailed, noticed, orphan, clearedSent, receiptHas, merged, childVars,
                   pathVars, lateModel, modelReq, confirmedBy, childInc, childWrites>>

RejectModel(i, r) ==
    /\ ModelInput(i) /\ modelPhase[i] = "pending"
    /\ r \in modelReplies /\ r.kind = "error" /\ OwnReply(i, r)
    /\ Read(r)
    /\ Refuse(i)

UnavailableModel(i) ==
    /\ ModelInput(i) /\ modelPhase[i] = "none"
    /\ UNCHANGED <<pendingModel, modelReplies>>
    /\ Refuse(i)

\* The child's model is unknown: after a broken reply, or a cancel while the write is
\* unanswered. Its child stops, so the next input starts a session that reports its options.
Stop(i, reason) ==
    /\ modelPhase' = [modelPhase EXCEPT ![i] = reason]
    /\ proc' = "dead" /\ attached' = NoGen /\ stored' = NoGen /\ curExit' = TRUE
    /\ EndTurn(i, IF reason = "cancelled" THEN "cancelled" ELSE "failure")
    /\ UNCHANGED <<running, nextGen, clearedGen, loading, sentCount, open, posts, refusedIn,
                   cancelReq, cancelSent, zombie, wrongDone, badSend, served, budgetVars,
                   steerFailed, noticed, orphan, clearedSent, receiptHas, merged, forceReq,
                   forceAsked, intentDue, recorded, oldExits, pathVars, lateModel, modelReq,
                   confirmedBy, childInc, childWrites>>

BrokenModel(i, r) ==
    /\ ModelInput(i) /\ modelPhase[i] = "pending"
    /\ r \in modelReplies /\ r.kind = "broken" /\ OwnReply(i, r)
    /\ modelReplies' = modelReplies \ {r} /\ pendingModel' = {}
    /\ Stop(i, "broken")

CancelModel(i) ==
    /\ ModelInput(i) /\ modelPhase[i] = "pending"
    /\ pendingModel' = {} /\ modelReplies' = modelReplies
    /\ Stop(i, "cancelled")

\* A late reply from an earlier child, or one whose id is no longer pending, changes nothing.
DiscardModelReply(r) ==
    /\ r \in modelReplies
    /\ (Key(r) \notin pendingModel \/ r.inc # childInc)
    /\ modelReplies' = modelReplies \ {r}
    /\ lateModel' = lateModel \cup
           {IF r.inc = childInc THEN "request"
            ELSE IF \E p \in pendingModel : p.id = r.id THEN "same_id_other_child"
            ELSE "incarnation"}
    /\ UNCHANGED <<running, proc, sessionVars, st, sentCount, turnOf, open, done, outcome,
                   posts, refusedIn, cancelReq, cancelSent, zombie, wrongDone, badSend, served,
                   budgetVars, extraVars, modelPhase, modelReq, confirmedBy, pendingModel,
                   childInc, childWrites>>

ModelSteps ==
    \/ ModelSpawn
    \/ (NewSession \/ AgyResponds \/ (\E i \in Inputs : Arrive(i) \/ Settle(i)))
       /\ UNCHANGED modelVars
    \/ open = {} /\ SendPrompt
    \/ \E r \in modelReplies : DiscardModelReply(r)
    \/ \E i \in Inputs :
           \/ RequestModel(i) \/ UnavailableModel(i) \/ CancelModel(i)
           \/ \E r \in modelReplies : ConfirmModel(i, r) \/ RejectModel(i, r) \/ BrokenModel(i, r)

ModelNext == ModelSteps /\ UNCHANGED <<http, nativePrompt>>
ModelSpec == Init /\ [][ModelNext]_<<vars, http, nativePrompt>>
\* A first prompt goes out only after the reply to its own write, from the child that
\* received the write, confirmed the requested model.
ModelConfirmedBeforePrompt ==
    \A i \in Inputs : sentCount[i] > 0 =>
        /\ modelPhase[i] = "confirmed"
        /\ modelReq[i] # NoReq /\ confirmedBy[i] = modelReq[i]
\* Only a broken reply or a cancelled write ends the child: a refusal keeps the session.
ModelRefusalKeepsSession ==
    proc = "dead" => \E i \in Inputs : modelPhase[i] \in {"broken", "cancelled"}
\* A broken reply never leaves its child serving the next input with that child's cache.
NoPromptAfterBrokenReply ==
    \A i, j \in Inputs : i < j /\ modelPhase[i] = "broken" /\ sentCount[j] > 0
        => modelReq[j].inc # modelReq[i].inc
\* Witness (expected to break alone): an earlier child's reply carrying the id of the live
\* child's pending write was discarded.
NoStaleModelReply == "same_id_other_child" \notin lateModel

\* Rules
AtMostOnePost == \A i \in Inputs : posts[i] <= 1
NoDuplicateExecution == \A i \in Inputs : sentCount[i] <= 1
NoForeignResponse == ~wrongDone
NoPromptToClearedSession == ~badSend
PostOnlyWithDisposition ==
    \A i \in Inputs : posts[i] >= 1 => turnOf[i] # None /\ done[turnOf[i]]
\* A turn's answer is posted only after every steered prompt in it has been answered.
AnswerCoversWholeSteer == \A i \in Inputs : posts[i] >= 1 => i \notin open
\* A failed steer is never covered as a plain answer: the post that covers it names the failure.
NoAnswerForRefusedSteer == \A i \in Inputs : posts[i] >= 1 /\ steerFailed[i] => noticed[i]
\* A sent input always has a durable owner: the turn whose origin list holds it.
DurableOwner == \A i \in Inputs : st[i] = "sent" => turnOf[i] # None
\* An input that had been sent when /clear ran is never queued again.
NoReviveAfterClear == \A i \in Inputs : clearedSent[i] => st[i] # "queued"
\* Every input a post covered, steered ones included, is named by that turn's receipt.
NoMissingOrigin == \A i \in Inputs : posts[i] >= 1 => receiptHas[i]
\* A running child, or one a restart left running, always has its own record for the sweep.
ChildRecorded == (proc = "up" \/ orphan) => recorded
\* Reachability witnesses (expected to break when checked alone): a steered input answered by
\* its turn, a failed steer covered by its turn's post, a steer that fails after /clear, and a
\* cancelled receipt that needed the durable merge.
NoSteeredAnswer ==
    ~\E i \in Inputs : turnOf[i] \notin {None, i} /\ posts[i] = 1 /\ outcome[turnOf[i]] = "answer"
NoUncertainCovered ==
    ~\E i \in Inputs : steerFailed[i] /\ posts[i] = 1
NoSteerFailAfterClear ==
    ~\E i \in Inputs : clearedSent[i] /\ steerFailed[i] /\ posts[i] = 1
\* Witness: a cancelled turn's receipt names a steered input only through the durable merge.
NoMergeOnCancel ==
    ~\E i \in Inputs : merged[i] /\ turnOf[i] # None /\ outcome[turnOf[i]] = "cancelled"
\* Witnesses: a forced stop arrives after session/cancel went out, and an earlier child's exit
\* report is still due while the next child runs.
NoPromotion == ~(forceReq /\ cancelSent /\ proc = "up")
\* The path fixed at boot holds for the whole process: no input goes to `-p` beside an ACP child.
SessionKeepsPath == ~switched
NoLateExit == ~(oldExits > 0 /\ proc = "up" /\ recorded)
AwaitingProvider == running /\ proc = "up" /\ open # {} /\ ~cancelReq
EveryInputSettles ==
    ([]<> ~AwaitingProvider) =>
        (\A i \in Inputs : (st[i] # "absent") ~> (posts[i] >= 1))
CancelSettles == \A i \in Inputs : (i \in open /\ cancelSent) ~> (posts[i] >= 1)
\* Liveness: a forced stop ends the open turn even if agy never answers its cancel.
ForceEndsTurn == forceReq ~> (open = {})
\* Liveness: a forced stop ends its child, also when agy's answer closed the turn first.
ForceEndsChild == forceAsked ~> (proc # "up")

NativeInit ==
    /\ InitBase /\ http = 0
    /\ nativePrompt = [inc |-> 0, lastError |-> 0, baseline |-> 0, proved |-> FALSE,
                       replies |-> {}, discarded |-> {}]

NativeSpawn ==
    /\ Spawn
    /\ nativePrompt' = [nativePrompt EXCEPT !.inc = @ + 1, !.lastError = 0]

NativeSend ==
    /\ open = {} /\ SendPrompt
    /\ \E proved \in BOOLEAN :
           nativePrompt' = [nativePrompt EXCEPT !.baseline = nativePrompt.lastError,
                                                !.proved = proved]

NativeErrorStep ==
    /\ open # {} /\ nativePrompt.lastError = nativePrompt.baseline
    /\ nativePrompt' = [nativePrompt EXCEPT !.lastError = @ + 1]
    /\ UNCHANGED vars

NativeResponse(key, readable) ==
    /\ open # {}
    /\ LET i == Min(open)
           live == [inc |-> nativePrompt.inc, id |-> IF nativePrompt.inc = 1 THEN i ELSE 1]
           newer == nativePrompt.lastError > nativePrompt.baseline
           verified == nativePrompt.proved /\ readable
           kind == IF cancelReq THEN "cancelled"
                   ELSE IF verified /\ newer THEN "failure" ELSE "answer"
           reply == [input |-> i, key |-> key, live |-> live, newer |-> newer,
                     verified |-> verified, cancelled |-> cancelReq]
       IN IF key = live
          THEN /\ Respond(kind)
               /\ nativePrompt' = [nativePrompt EXCEPT !.replies = @ \cup {reply}]
          ELSE /\ nativePrompt' = [nativePrompt EXCEPT !.discarded = @ \cup
                       {IF key.inc # live.inc THEN "incarnation" ELSE "request"}]
               /\ UNCHANGED vars

NativeSteps ==
    \/ NativeSpawn \/ NativeSend \/ NativeErrorStep
    \/ \E inc \in 0..2, id \in Inputs, readable \in BOOLEAN :
           NativeResponse([inc |-> inc, id |-> id], readable)
    \/ (CreateSession \/ UserStop \/ SendCancel \/ CancelDeadline \/
        (\E i \in Inputs : Arrive(i) \/ Settle(i))) /\ UNCHANGED nativePrompt

NativeNext == NativeSteps /\ UNCHANGED <<http, modelVars>>

NativeSpec ==
    /\ NativeInit /\ [][NativeNext]_<<vars, http, nativePrompt>>
    /\ WF_coreVars(NativeSpawn) /\ WF_coreVars(CreateSession) /\ WF_coreVars(NativeSend)
    /\ WF_coreVars(SendCancel) /\ WF_coreVars(CancelDeadline)
    /\ \A i \in Inputs : WF_coreVars(Settle(i))

NativeResponseSettles ==
    /\ \A r \in nativePrompt.replies :
           r.key = r.live /\ done[r.input] /\ outcome[r.input] =
               IF r.cancelled THEN "cancelled"
               ELSE IF r.verified /\ r.newer THEN "failure" ELSE "answer"
    /\ \A i \in Inputs : outcome[i] \in {"answer", "failure"} =>
           \E r \in nativePrompt.replies : r.input = i

\* Explicit HTTP cancel of the surviving recorded relay. Keep this state space
\* separate from the direct actor's turn and process-lifetime model.
Proof(owner, log) == [channel |-> 1, owner |-> owner, nonce |-> 1, log |-> log]
Original == Proof("owner", 1)
Successor == Proof("next_owner", 1)
ReusedNonce == Proof("owner", 2)
OtherChannel == [Original EXCEPT !.channel = 2]
NoHttpRequest == [Original EXCEPT !.log = 0]

HttpInit ==
    /\ InitBase /\ nativePrompt = 0
    /\ http = [status |-> "turn_active", row |-> Original, relay |-> Original,
            request |-> NoHttpRequest, count |-> 0, waiting |-> {2}, wrong |-> FALSE]

HttpExpire ==
    /\ http.status = "turn_active"
    /\ http' = [http EXCEPT !.status = "disconnected"]

HttpForward(proof) ==
    /\ http.status = "disconnected"
    /\ http.request = NoHttpRequest
    /\ http' = [http EXCEPT !.request = proof]

\* A new owner can claim the row, or the socket can now serve a different log
\* with the same nonce. Those changes can happen after origin selection.
HttpOwnerMoves ==
    /\ http.status = "disconnected" /\ http.row = Original
    /\ http' = [http EXCEPT !.row = Successor]
HttpSocketReused ==
    /\ http.status = "disconnected" /\ http.relay = Original
    /\ http' = [http EXCEPT !.relay = ReusedNonce]

HttpMatches == http.request = http.row /\ http.row = http.relay
HttpReceive ==
    /\ http.request # NoHttpRequest
    /\ LET send == HttpMatches /\ http.count = 0
       IN http' = [http EXCEPT !.request = NoHttpRequest,
                    !.count = IF send THEN @ + 1 ELSE @,
                    !.wrong = @ \/ (send /\ ~HttpMatches)]

HttpSteps ==
    \/ HttpExpire \/ HttpOwnerMoves \/ HttpSocketReused \/ HttpReceive
    \/ \E proof \in {Original, Successor, ReusedNonce, OtherChannel} : HttpForward(proof)

HttpNext == HttpSteps /\ UNCHANGED <<vars, nativePrompt>>

HttpAtMostOnce == http.count <= 1
HttpRejectsForeign == ~http.wrong
HttpKeepsQueue == http.waiting = {2}
CutoverSessionInit ==
    /\ InitBase /\ nativePrompt = 0
    /\ http = [aOpen |-> TRUE, member |-> FALSE, bOpen |-> FALSE,
                refused |-> FALSE, notice |-> FALSE, posts |-> 0,
                selector |-> "old", retries |-> 0, outcome |-> "pending"]
CutoverJoin ==
    /\ http.aOpen /\ ~http.member /\ http.posts = 0
    /\ http' = [http EXCEPT !.member = TRUE, !.bOpen = TRUE]
CutoverOlderReply ==
    /\ http.aOpen /\ http' = [http EXCEPT !.aOpen = FALSE]
CutoverSteerReply ==
    /\ http.member /\ http.bOpen
    /\ \E failed \in BOOLEAN :
        http' = [http EXCEPT !.bOpen = FALSE, !.refused = failed]
CutoverPost ==
    /\ ~http.aOpen /\ ~http.bOpen /\ http.posts = 0
    /\ http' = [http EXCEPT !.posts = 1, !.notice = http.refused]
MediaError ==
    /\ http.aOpen /\ ~http.member /\ http.outcome = "pending"
    /\ \E cause \in {"budget","ordinary"} :
        http' = [http EXCEPT !.outcome = cause, !.selector = IF cause = "budget" THEN "none" ELSE @]
FreshPrompt ==
    /\ http.aOpen /\ ~http.member /\ http.outcome = "budget" /\ http.retries = 0
    /\ http' = [http EXCEPT !.selector = "fresh", !.retries = @ + 1, !.outcome = "pending"]
ClearSelector ==
    /\ http.selector # "none"
    /\ http' = [http EXCEPT !.selector = "none", !.outcome = "clear"]
SingleRecovery ==
    /\ http.retries <= 1
    /\ http.outcome = "ordinary" => http.selector = IF http.retries = 0 THEN "old" ELSE "fresh"
    /\ http.outcome \in {"budget","clear"} => http.selector = "none"
CutoverSessionNext ==
    (CutoverJoin \/ CutoverOlderReply \/ CutoverSteerReply \/ CutoverPost \/ MediaError \/ FreshPrompt \/ ClearSelector)
    /\ UNCHANGED <<vars, nativePrompt>>
CutoverSessionSpec == CutoverSessionInit /\ [][CutoverSessionNext]_<<vars, http, nativePrompt>>
CutoverPostOnceAndExplainsRefusal ==
    /\ http.posts <= 1
    /\ http.posts = 1 => ~http.aOpen /\ ~http.bOpen /\ (http.refused => http.notice)
    /\ http.bOpen => http.member

=============================================================================
