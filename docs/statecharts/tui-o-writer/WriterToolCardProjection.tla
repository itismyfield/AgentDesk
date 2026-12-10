---------------------- MODULE WriterToolCardProjection ----------------------
EXTENDS Naturals, Sequences

VARIABLES phase, native, projected, saved, receipt, posts
vars == <<phase, native, projected, saved, receipt, posts>>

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

Observe ==
    /\ phase = "new"
    /\ phase' = "observed"
    /\ UNCHANGED <<native, projected, saved, receipt, posts>>

Resolve ==
    /\ phase = "observed"
    /\ phase' = IF native.result = "unconfirmed" THEN "unconfirmed" ELSE "resolved"
    /\ UNCHANGED <<native, projected, saved, receipt, posts>>

Project ==
    /\ phase \in {"resolved", "unconfirmed"}
    /\ projected' =
        (IF native.repl THEN <<"REPL summary">> ELSE <<>>) \o
        (IF native.result = "success" /\ ~native.summary
         THEN <<>> ELSE <<PollLine[native.result]>>)
    /\ phase' = "projected"
    /\ UNCHANGED <<native, saved, receipt, posts>>

ExcludeEmpty ==
    /\ phase = "projected" /\ receipt = "none" /\ projected = <<>>
    /\ phase' = "settled"
    /\ receipt' = "Excluded"
    /\ UNCHANGED <<native, projected, saved, posts>>

PrepareVisible ==
    /\ phase = "projected" /\ receipt = "none" /\ projected # <<>>
    /\ phase' = "prepared"
    /\ saved' = projected
    /\ receipt' = "Prepared"
    /\ UNCHANGED <<native, projected, posts>>

PostPrepared ==
    /\ phase \in {"prepared", "retry"}
    /\ phase' = "sent"
    /\ posts' = Append(posts, saved)
    /\ UNCHANGED <<native, projected, saved, receipt>>

Crash ==
    /\ phase \in {"prepared", "sent", "settled"}
    /\ phase' = "new"
    /\ projected' = <<>>
    /\ UNCHANGED <<native, saved, receipt, posts>>

RecordPosted ==
    /\ phase = "sent" \/ (phase = "projected" /\ receipt = "Prepared" /\ posts = <<saved>>)
    /\ phase' = "settled"
    /\ receipt' = "Posted"
    /\ UNCHANGED <<native, projected, saved, posts>>

ConfirmMissing ==
    /\ phase = "projected" /\ receipt = "Prepared" /\ posts = <<>>
    /\ phase' = "retry"
    /\ UNCHANGED <<native, projected, saved, receipt, posts>>

SkipAcked ==
    /\ phase = "projected" /\ receipt \in {"Posted", "Excluded"}
    /\ phase' = "settled"
    /\ UNCHANGED <<native, projected, saved, receipt, posts>>

Next ==
    Observe \/ Resolve \/ Project \/ ExcludeEmpty \/ PrepareVisible \/ PostPrepared
    \/ Crash \/ RecordPosted \/ ConfirmMissing \/ SkipAcked

FailureVisible ==
    (phase \in {"projected", "prepared", "sent", "retry", "settled"} /\ native.result = "failure")
    => \E i \in 1..Len(projected): projected[i] = "Poll failure"

FreshEmptyNeverPosts ==
    (native.prior = "none" /\ native.result = "success" /\ ~native.summary /\ ~native.repl)
    => posts = <<>>

PreparedBytesPreserved ==
    /\ (native.prior # "none" => saved = <<"legacy card">>)
    /\ (\A i \in 1..Len(posts): posts[i] = saved /\ saved # <<>>)

AtMostOnePost == Len(posts) <= 1

=============================================================================
