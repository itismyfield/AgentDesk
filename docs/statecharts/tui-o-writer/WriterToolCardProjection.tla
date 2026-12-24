---------------------- MODULE WriterToolCardProjection ----------------------
EXTENDS Naturals, Sequences

CONSTANTS ThrottledEnds, EndingReceipts, RefillsBudget
VARIABLES phase, native, projected, saved, receipt, posts, unknown, edit, budget
vars == <<phase, native, projected, saved, receipt, posts, unknown, edit>>

Results == {"success", "failure", "unconfirmed"}
PollLine == [r \in Results |-> CASE r = "success" -> "Poll success"
                                 [] r = "failure" -> "Poll failure"
                                 [] OTHER -> "Poll pending"]

Init ==
    /\ phase = "new"
    /\ native \in [result: Results, summary: BOOLEAN, repl: BOOLEAN,
                    prior: {"none", "Prepared", "sent", "Posted"}]
    /\ projected = <<>>
    /\ saved = IF native.prior = "none" THEN <<>> ELSE <<"legacy card">>
    /\ receipt = CASE native.prior = "none" -> "none"
                    [] native.prior = "Posted" -> "Posted"
                    [] OTHER -> "Prepared"
    /\ posts = IF native.prior \in {"sent", "Posted"} THEN <<saved>> ELSE <<>>
    /\ unknown = (native.prior \in {"Prepared", "sent"})
    /\ edit = "none"

Observe ==
    /\ phase = "new"
    /\ phase' = "observed"
    /\ UNCHANGED <<native, projected, saved, receipt, posts, unknown, edit>>

Resolve ==
    /\ phase = "observed"
    /\ phase' = IF native.result = "unconfirmed" THEN "unconfirmed" ELSE "resolved"
    /\ UNCHANGED <<native, projected, saved, receipt, posts, unknown, edit>>

Project ==
    /\ phase \in {"resolved", "unconfirmed"}
    /\ projected' =
        (IF native.repl THEN <<"REPL summary">> ELSE <<>>) \o
        (IF native.result = "success" /\ ~native.summary
         THEN <<>> ELSE <<PollLine[native.result]>>)
    /\ phase' = "projected"
    /\ UNCHANGED <<native, saved, receipt, posts, unknown, edit>>

ExcludeEmpty ==
    /\ phase = "projected" /\ receipt = "none" /\ projected = <<>>
    /\ phase' = "settled"
    /\ receipt' = "Excluded"
    /\ UNCHANGED <<native, projected, saved, posts, unknown, edit>>

PrepareVisible ==
    /\ phase = "projected" /\ receipt = "none" /\ projected # <<>>
    /\ phase' = "prepared"
    /\ saved' = projected
    /\ receipt' = "Prepared"
    /\ UNCHANGED <<native, projected, posts, unknown, edit>>

PostPrepared ==
    /\ phase \in {"prepared", "retry"}
    /\ phase' = "sent"
    /\ posts' = Append(posts, saved)
    /\ unknown' = TRUE
    /\ UNCHANGED <<native, projected, saved, receipt, edit>>

LosePrepared ==
    /\ phase \in {"prepared", "retry"}
    /\ phase' = "sent"
    /\ unknown' = TRUE
    /\ UNCHANGED <<native, projected, saved, receipt, posts, edit>>

ThrottlePrepared ==
    /\ phase \in {"prepared", "retry"}
    /\ phase' = IF ThrottledEnds THEN "settled" ELSE "unsent"
    /\ receipt' = IF ThrottledEnds THEN "Unresolved" ELSE "NotSent"
    /\ UNCHANGED <<native, projected, saved, posts, unknown, edit>>

ResendUnsent ==
    /\ phase = "unsent" \/ (phase = "projected" /\ receipt = "NotSent")
    /\ phase' = "prepared"
    /\ receipt' = "Prepared"
    /\ UNCHANGED <<native, projected, saved, posts, unknown, edit>>

ExcludeStaleUnsent ==
    /\ phase = "projected" /\ receipt = "NotSent"
    /\ phase' = "settled"
    /\ receipt' = "Excluded"
    /\ UNCHANGED <<native, projected, saved, posts, unknown, edit>>

Crash ==
    /\ phase \in {"prepared", "unsent", "sent", "settled"}
    /\ phase' = "new"
    /\ projected' = <<>>
    /\ unknown' = (unknown \/ phase = "prepared")
    /\ UNCHANGED <<native, saved, receipt, posts, edit>>

AwaitsHistory == phase = "sent" \/ (phase = "projected" /\ receipt = "Prepared")

RecordPosted ==
    /\ AwaitsHistory /\ posts = <<saved>>
    /\ phase' = "settled"
    /\ receipt' = "Posted"
    /\ UNCHANGED <<native, projected, saved, posts, unknown, edit>>

ConfirmMissing ==
    /\ AwaitsHistory /\ posts = <<>>
    /\ \/ ~budget.retried /\ phase' = "retry" /\ UNCHANGED receipt
       \/ phase' = "settled" /\ receipt' = "NotFound"
    /\ UNCHANGED <<native, projected, saved, posts, unknown, edit>>

HistoryUnproved ==
    /\ AwaitsHistory
    /\ phase' = "settled"
    /\ receipt' \in {"Unresolved", "Ambiguous"}
    /\ UNCHANGED <<native, projected, saved, posts, unknown, edit>>

SkipAcked ==
    /\ phase = "projected"
    /\ receipt \in {"Posted", "Excluded", "Unresolved", "Ambiguous", "NotFound"}
    /\ phase' = "settled"
    /\ UNCHANGED <<native, projected, saved, receipt, posts, unknown, edit>>

ObserveEdit ==
    /\ phase = "settled" /\ edit = "none"
    /\ edit' = "due"
    /\ UNCHANGED <<phase, native, projected, saved, receipt, posts, unknown>>

EndEdit ==
    /\ phase = "settled" /\ edit = "due"
    /\ receipt \in EndingReceipts
    /\ edit' = "done"
    /\ UNCHANGED <<phase, native, projected, saved, receipt, posts, unknown>>

Next ==
    Observe \/ Resolve \/ Project \/ ExcludeEmpty \/ PrepareVisible \/ PostPrepared
    \/ LosePrepared \/ ThrottlePrepared \/ ResendUnsent \/ ExcludeStaleUnsent \/ Crash \/ RecordPosted
    \/ ConfirmMissing \/ HistoryUnproved \/ SkipAcked \/ ObserveEdit \/ EndEdit

CountBudget ==
    budget' = [retried |-> \/ phase' = "retry"
                           \/ budget.retried /\ ~(RefillsBudget /\ receipt = "NotSent" /\ receipt' = "Prepared"),
               counted |-> IF phase \in {"prepared", "retry"} /\ phase' = "sent" /\ budget.counted < 3
                           THEN budget.counted + 1 ELSE budget.counted]

FailureVisible ==
    (phase \in {"projected", "prepared", "unsent", "sent", "retry", "settled"} /\ native.result = "failure")
    => \E i \in 1..Len(projected): projected[i] = "Poll failure"

FreshEmptyNeverPosts ==
    (native.prior = "none" /\ native.result = "success" /\ ~native.summary /\ ~native.repl)
    => posts = <<>>

PreparedBytesPreserved ==
    /\ (native.prior # "none" => saved = <<"legacy card">>)
    /\ (\A i \in 1..Len(posts): posts[i] = saved /\ saved # <<>>)

AtMostOnePost == Len(posts) <= 1
UnsentStaysOwed == receipt \in {"Unresolved", "Ambiguous", "NotFound"} => unknown
OneCountedRetry == budget.counted <= 2
EditDebtEnds == (phase = "settled" /\ edit = "due") => ENABLED EndEdit

CONSTANTS CloseOnCalls, WindowSeconds
VARIABLE batch

InitialBatch == [phase |-> "collecting", time |-> 0, calls |-> 0,
             boundary |-> 0, durableBoundary |-> 0, posts |-> 0,
             id |-> 0, durableId |-> 0, results |-> 0, applied |-> 0,
             editId |-> 0, firstResult |-> 0]

ProjectionInit ==
    /\ Init /\ batch = InitialBatch
    /\ budget = [retried |-> FALSE,
                 counted |-> IF native.prior \in {"sent", "Posted"} THEN 1 ELSE 0]
ProjectionNext == Next /\ CountBudget /\ UNCHANGED batch

CallInit == /\ batch = InitialBatch
            /\ phase = 0 /\ native = 0 /\ projected = 0
            /\ saved = 0 /\ receipt = 0 /\ posts = 0 /\ unknown = 0 /\ edit = 0 /\ budget = 0

ObserveCall ==
    /\ batch.phase = "collecting" /\ batch.calls < 8 /\ batch.time < WindowSeconds
    /\ LET count == batch.calls + 1 IN
       batch' = IF CloseOnCalls /\ count = 8
                THEN [batch EXCEPT !.calls = count, !.phase = "closed",
                                   !.boundary = count, !.durableBoundary = count]
                ELSE [batch EXCEPT !.calls = count]

CloseOnTime ==
    /\ CloseOnCalls /\ batch.phase = "collecting" /\ batch.time = WindowSeconds - 1 /\ batch.calls > 0
    /\ batch' = [batch EXCEPT !.time = WindowSeconds, !.phase = "closed",
                              !.boundary = batch.calls, !.durableBoundary = batch.calls]

CloseOnBody ==
    /\ batch.phase = "collecting" /\ batch.calls > 0
    /\ batch' = [batch EXCEPT !.phase = "closed", !.boundary = batch.calls,
                              !.durableBoundary = batch.calls]

AdvanceTime ==
    /\ batch.calls > 0 /\ batch.time < 6
    /\ ~(CloseOnCalls /\ batch.phase = "collecting" /\ batch.time = WindowSeconds - 1)
    /\ batch' = [batch EXCEPT !.time = @ + 1]

PublishCallCard ==
    /\ batch.phase = "closed" /\ batch.durableId = 0
    /\ batch' = [batch EXCEPT !.phase = "posted", !.id = 100,
                              !.durableId = 100, !.posts = @ + 1]

ReplayCallCard ==
    /\ batch.phase = "replay"
    /\ batch' = [batch EXCEPT !.phase = IF batch.durableId = 0 THEN "closed" ELSE "posted",
                              !.boundary = batch.durableBoundary, !.id = batch.durableId]

CrashCallCard ==
    /\ batch.phase \in {"closed", "posted"}
    /\ batch' = [batch EXCEPT !.phase = "replay", !.boundary = 0, !.id = 0]

ObserveResult ==
    /\ batch.phase = "posted" /\ batch.results < batch.durableBoundary
    /\ batch' = [batch EXCEPT !.results = @ + 1,
                              !.firstResult = IF batch.results = batch.applied THEN batch.time ELSE @]

EditCallCard ==
    /\ batch.phase = "posted" /\ batch.applied < batch.results
    /\ batch.time >= batch.firstResult + WindowSeconds
    /\ batch' = [batch EXCEPT !.editId = batch.durableId,
                              !.applied = batch.results]

CallNext == /\ ObserveCall \/ CloseOnTime \/ CloseOnBody \/ AdvanceTime \/ PublishCallCard
               \/ ReplayCallCard \/ CrashCallCard \/ ObserveResult \/ EditCallCard
            /\ UNCHANGED <<vars, budget>>

CallDeadline == (batch.calls = 8 \/ (batch.calls > 0 /\ batch.time >= WindowSeconds))
                => batch.phase # "collecting"

ReplayKeepsBoundary == batch.phase \in {"closed", "posted"} => batch.boundary = batch.durableBoundary
ReplayKeepsMessage == /\ batch.phase = "posted" => batch.id = batch.durableId /\ batch.id # 0
                     /\ batch.applied > 0 => batch.editId = batch.durableId /\ batch.editId # 0
CallCardPostsOnce == batch.posts <= 1

=============================================================================
