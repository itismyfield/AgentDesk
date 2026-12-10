---------------------------- MODULE FrameRetention ----------------------------
(* injected_frames.json retention and per-channel derived views.
   An entry is AgentDesk's record of one injected frame. Its row in a native transcript is
   judged by a reader: a recorded frame is AgentDesk's own, an unrecorded one a person's.
   Live entries (queue-held, open native settlement) carry the rows still to be judged,
   including the rows a restart replays. Passive entries are settled evidence a resumed
   transcript can still need.
   Prune removes passive entries; a write publishes the file and invalidates derived views. *)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Prune,      \* "none" (current), "age" (time only, no protection), "survival" (proposed)
    Views       \* "global" (one revision for the file), "channel" (revision per channel)

Transcripts == {"t1"}
Channels == {"c1", "c2"}
Entries == {"e1", "e2", "e3"}
NoPath == "none"
\* e3 is a path-less entry: migrated V1 or an attempt never bound to a transcript.
PathOf(e) == IF e = "e3" THEN NoPath ELSE "t1"
ChanOf(e) == IF e = "e2" THEN "c2" ELSE "c1"
Retention == 1
MaxAge == Retention

VARIABLES
    exists,     \* transcript file still on disk
    age,        \* days since the transcript last changed
    ledger,     \* "never" | "live" | "passive" | "pruned"
    retired,    \* days an entry has been passive and free of ledger ownership
    readers,    \* transcripts with a live binding or recorded resume target
    pending,    \* entries whose transcript row is not yet judged
    misjudged,  \* a reader judged an AgentDesk row as a person's input
    viewOk,     \* the channel's derived view is current
    view,       \* the entries the channel's derived view answered from
    foreign     \* a write invalidated a view of a channel it did not touch

vars == <<exists, age, ledger, retired, readers, pending, misjudged, viewOk, view, foreign>>

Kept(e) == ledger[e] \in {"live", "passive"}
KeptOf(c) == {e \in Entries : ChanOf(e) = c /\ Kept(e)}
\* Live entries and readers currently judging a row protect the whole transcript.
LedgerProtected(t) == \E e \in Entries : PathOf(e) = t /\ (ledger[e] = "live" \/ e \in pending)

Protected(t) == t \in readers \/ LedgerProtected(t)

Retirable(e) ==
    /\ ledger[e] = "passive"
    /\ IF PathOf(e) = NoPath
         THEN retired[e] >= Retention
         ELSE ~LedgerProtected(PathOf(e)) /\ (~exists[PathOf(e)] \/
              (~Protected(PathOf(e)) /\ age[PathOf(e)] >= Retention /\ retired[e] >= Retention))

Prunable(e) ==
    CASE Prune = "none" -> FALSE
      [] Prune = "age" -> Kept(e) /\ IF PathOf(e) = NoPath THEN TRUE
                                     ELSE ~exists[PathOf(e)] \/ age[PathOf(e)] >= Retention
      [] Prune = "survival" -> Retirable(e)

\* Publishing a change to entry e invalidates derived views.
Invalidate(e) ==
    IF Views = "global"
      THEN /\ viewOk' = [c \in Channels |-> FALSE]
           /\ foreign' = (foreign \/ \E c \in Channels : c # ChanOf(e) /\ viewOk[c])
      ELSE /\ viewOk' = [viewOk EXCEPT ![ChanOf(e)] = FALSE]
           /\ UNCHANGED foreign

Init ==
    /\ exists = [t \in Transcripts |-> TRUE]
    /\ age = [t \in Transcripts |-> 0]
    /\ ledger = [e \in Entries |-> "never"]
    /\ retired = [e \in Entries |-> 0]
    /\ readers \in SUBSET Transcripts
    /\ pending = {}
    /\ misjudged = FALSE
    /\ viewOk = [c \in Channels |-> FALSE]
    /\ view = [c \in Channels |-> {}]
    /\ foreign = FALSE

\* The frame is recorded before its paste reaches the transcript.
Inject(e) ==
    /\ ledger[e] = "never"
    /\ IF PathOf(e) = NoPath THEN TRUE ELSE exists[PathOf(e)]
    /\ ledger' = [ledger EXCEPT ![e] = "live"]
    /\ pending' = pending \cup {e}
    /\ age' = IF PathOf(e) = NoPath THEN age ELSE [age EXCEPT ![PathOf(e)] = 0]
    /\ Invalidate(e)
    /\ UNCHANGED <<exists, retired, readers, misjudged, view>>

JudgeRow(e) ==
    /\ e \in pending
    /\ pending' = pending \ {e}
    /\ misjudged' = (misjudged \/ ~Kept(e))
    /\ UNCHANGED <<exists, age, ledger, retired, readers, viewOk, view, foreign>>

Settle(e) ==
    /\ ledger[e] = "live"
    /\ e \notin pending
    /\ ledger' = [ledger EXCEPT ![e] = "passive"]
    /\ retired' = [retired EXCEPT ![e] = 0]
    /\ Invalidate(e)
    /\ UNCHANGED <<exists, age, readers, pending, misjudged, view>>

(* A recorded reader can resume settled rows even with no in-flight turns.
   Its replay set is independent of whether pruning kept the rows. *)
Restart ==
    /\ pending' = pending \cup {e \in Entries :
         IF PathOf(e) = NoPath THEN ledger[e] = "live"
         ELSE exists[PathOf(e)] /\
              ((PathOf(e) \in readers /\ ledger[e] # "never")
                \/ (LedgerProtected(PathOf(e)) /\ Kept(e)))}
    /\ viewOk' = [c \in Channels |-> FALSE]
    /\ UNCHANGED <<exists, age, ledger, retired, readers, misjudged, view, foreign>>

\* A session writing or resuming the transcript.
Touch(t) ==
    /\ exists[t]
    /\ age[t] > 0
    /\ age' = [age EXCEPT ![t] = 0]
    /\ UNCHANGED <<exists, ledger, retired, readers, pending, misjudged, viewOk, view, foreign>>

Tick ==
    /\ \/ \E t \in Transcripts : age[t] < MaxAge
       \/ \E e \in Entries : ledger[e] = "passive" /\
           IF LedgerProtected(PathOf(e)) THEN retired[e] # 0 ELSE retired[e] < MaxAge
    /\ age' = [t \in Transcripts |-> IF age[t] < MaxAge THEN age[t] + 1 ELSE age[t]]
    /\ retired' = [e \in Entries |->
                     IF LedgerProtected(PathOf(e)) THEN 0
                     ELSE IF ledger[e] = "passive" /\ retired[e] < MaxAge
                            THEN retired[e] + 1 ELSE retired[e]]
    /\ UNCHANGED <<exists, ledger, readers, pending, misjudged, viewOk, view, foreign>>

\* A missing transcript cannot be replayed, even while a binding still names it.
Delete(t) ==
    /\ exists[t]
    /\ exists' = [exists EXCEPT ![t] = FALSE]
    /\ pending' = {e \in pending : PathOf(e) # t}
    /\ UNCHANGED <<age, ledger, retired, readers, misjudged, viewOk, view, foreign>>

\* Closing a runtime binding removes its reader. Pending or reserved resumes
\* keep the transcript in readers until those independent references end.
Detach(t) ==
    /\ t \in readers
    /\ readers' = readers \ {t}
    /\ UNCHANGED <<exists, age, ledger, retired, pending, misjudged, viewOk, view, foreign>>

PruneEntry(e) ==
    /\ Prunable(e)
    /\ ledger' = [ledger EXCEPT ![e] = "pruned"]
    /\ Invalidate(e)
    /\ UNCHANGED <<exists, age, retired, readers, pending, misjudged, view>>

ReadView(c) ==
    /\ ~viewOk[c]
    /\ viewOk' = [viewOk EXCEPT ![c] = TRUE]
    /\ view' = [view EXCEPT ![c] = KeptOf(c)]
    /\ UNCHANGED <<exists, age, ledger, retired, readers, pending, misjudged, foreign>>

Next ==
    \/ \E e \in Entries : Inject(e) \/ JudgeRow(e) \/ Settle(e) \/ PruneEntry(e)
    \/ \E t \in Transcripts : Touch(t) \/ Delete(t) \/ Detach(t)
    \/ \E c \in Channels : ReadView(c)
    \/ Restart
    \/ Tick

\* The worker-local periodic sweep supplies an opportunity even without ledger writes.
Spec == Init /\ [][Next]_vars /\ \A e \in Entries : WF_vars(PruneEntry(e))

\* (a) No AgentDesk frame row of a transcript still being read is judged a person's input.
NoMisjudge == ~misjudged
\* (b) A current derived view answers exactly what the ledger holds for its channel.
ViewConsistent == \A c \in Channels : viewOk[c] => view[c] = KeptOf(c)
\* (b) A write to one channel's entries leaves every other channel's view current.
NoForeignInvalidation == ~foreign

\* An entry that remains eligible is eventually removed.
Retired(e) == Retirable(e)
EventuallyPruned == \A e \in Entries : Retired(e) ~> (~Kept(e) \/ ~Retired(e))
=============================================================================
