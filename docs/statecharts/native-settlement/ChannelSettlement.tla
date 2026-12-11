---------------------------- MODULE ChannelSettlement ----------------------------
(* Native settlement. Before (After = FALSE): every channel's history commit takes the one
   shared history lock (cache Mutex + flock) and scans and publishes the whole file under it,
   one finalizer actor awaits each native cleanup's DB terminal receipt in turn, and a NotSent
   sibling counts as a receipt rival.
   After (After = TRUE): each channel's ChannelSettlement owns its own commit and effect work,
   one uncommitted candidate per channel, and NotSent/Abandoned siblings leave the rival set.
   A channel in Stuck can stall forever inside its publish/fsync or inside its DB write. *)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    After,
    Channels,
    Stuck,
    Clearers

ASSUME After \in BOOLEAN /\ Stuck \subseteq Channels /\ Clearers \subseteq Channels

VARIABLES
    writing,      \* channels whose commit holds the history lock (shared Before, own After)
    commit,       \* first native event of a channel: Idle | Want | Writing | Durable
    follow,       \* the same channel's next event, issued while its first commit is in flight
    ioStalled,    \* channels whose publish/fsync never returns
    clear,        \* /clear custody admission: Idle | Try | Done
    unknown,      \* /clear answered with count_unknown
    finQ,         \* finalizer mailbox, FIFO
    active,       \* channels whose cleanup DB write is being awaited
    cleanup,      \* native cleanup: Idle | Queued | DbWait | Done
    dbStalled,    \* channels whose terminal receipt DB write never returns
    sibling,      \* the NoKey attempt of the shared original: NotSent
    receipt,      \* the writer-confirmed sibling's receipt: Idle | Accepted | Refused
    notice        \* an InputNotSent notice was raised for the original

vars == <<writing, commit, follow, ioStalled, clear, unknown, finQ, active, cleanup,
          dbStalled, sibling, receipt, notice>>

Phases == {"Idle", "Want", "Writing", "Durable"}

Unresolved == {"Planned", "Bound", "Keyed", "Receipted", "Barriered"}

IoBlockers(c) == IF After THEN writing \cap {c} ELSE writing

DbBlockers(c) == IF After THEN active \cap {c} ELSE active

Rivals == IF After THEN Unresolved ELSE Unresolved \cup {"NotSent", "Abandoned"}

TypeOK ==
    /\ writing \subseteq Channels
    /\ commit \in [Channels -> Phases]
    /\ follow \in [Channels -> Phases]
    /\ ioStalled \subseteq Stuck
    /\ clear \in [Channels -> {"Idle", "Try", "Done"}]
    /\ unknown \in [Channels -> BOOLEAN]
    /\ active \subseteq Channels
    /\ cleanup \in [Channels -> {"Idle", "Queued", "DbWait", "Done"}]
    /\ dbStalled \subseteq Stuck
    /\ sibling = "NotSent"
    /\ receipt \in {"Idle", "Accepted", "Refused"}
    /\ notice \in BOOLEAN

Init ==
    /\ writing = {}
    /\ commit = [c \in Channels |-> "Idle"]
    /\ follow = [c \in Channels |-> "Idle"]
    /\ ioStalled = {}
    /\ clear = [c \in Channels |-> "Idle"]
    /\ unknown = [c \in Channels |-> FALSE]
    /\ finQ = <<>>
    /\ active = {}
    /\ cleanup = [c \in Channels |-> "Idle"]
    /\ dbStalled = {}
    /\ sibling = "NotSent"
    /\ receipt = "Idle"
    /\ notice = FALSE

HistoryOnly == UNCHANGED <<clear, unknown, finQ, active, cleanup, dbStalled, sibling, receipt, notice>>

Arrive(c) ==
    /\ commit[c] = "Idle"
    /\ commit' = [commit EXCEPT ![c] = "Want"]
    /\ UNCHANGED <<writing, follow, ioStalled>> /\ HistoryOnly

Lock(c) ==
    /\ commit[c] = "Want"
    /\ IoBlockers(c) = {}
    /\ writing' = writing \cup {c}
    /\ commit' = [commit EXCEPT ![c] = "Writing"]
    /\ UNCHANGED <<follow, ioStalled>> /\ HistoryOnly

StallIo(c) ==
    /\ c \in Stuck
    /\ c \in writing
    /\ c \notin ioStalled
    /\ ioStalled' = ioStalled \cup {c}
    /\ UNCHANGED <<writing, commit, follow>> /\ HistoryOnly

Publish(c) ==
    /\ commit[c] = "Writing"
    /\ c \notin ioStalled
    /\ writing' = writing \ {c}
    /\ commit' = [commit EXCEPT ![c] = "Durable"]
    /\ UNCHANGED <<follow, ioStalled>> /\ HistoryOnly

FollowArrive(c) ==
    /\ commit[c] = "Writing"
    /\ follow[c] = "Idle"
    /\ follow' = [follow EXCEPT ![c] = "Want"]
    /\ UNCHANGED <<writing, commit, ioStalled>> /\ HistoryOnly

FollowLock(c) ==
    /\ follow[c] = "Want"
    /\ IoBlockers(c) = {}
    /\ writing' = writing \cup {c}
    /\ follow' = [follow EXCEPT ![c] = "Writing"]
    /\ UNCHANGED <<commit, ioStalled>> /\ HistoryOnly

FollowPublish(c) ==
    /\ follow[c] = "Writing"
    /\ c \notin ioStalled
    /\ writing' = writing \ {c}
    /\ follow' = [follow EXCEPT ![c] = "Durable"]
    /\ UNCHANGED <<commit, ioStalled>> /\ HistoryOnly

ClearTry(c) ==
    /\ c \in Clearers
    /\ clear[c] = "Idle"
    /\ clear' = [clear EXCEPT ![c] = "Try"]
    /\ UNCHANGED <<writing, commit, follow, ioStalled, unknown, finQ, active, cleanup,
                   dbStalled, sibling, receipt, notice>>

ClearAdmit(c) ==
    /\ clear[c] = "Try"
    /\ IoBlockers(c) \subseteq {c}
    /\ clear' = [clear EXCEPT ![c] = "Done"]
    /\ UNCHANGED <<writing, commit, follow, ioStalled, unknown, finQ, active, cleanup,
                   dbStalled, sibling, receipt, notice>>

ClearBusy(c) ==
    /\ clear[c] = "Try"
    /\ ~(IoBlockers(c) \subseteq {c})
    /\ clear' = [clear EXCEPT ![c] = "Done"]
    /\ unknown' = [unknown EXCEPT ![c] = TRUE]
    /\ UNCHANGED <<writing, commit, follow, ioStalled, finQ, active, cleanup,
                   dbStalled, sibling, receipt, notice>>

FinalizerOnly == UNCHANGED <<writing, commit, follow, ioStalled, clear, unknown, sibling, receipt, notice>>

Submit(c) ==
    /\ commit[c] = "Durable"
    /\ cleanup[c] = "Idle"
    /\ cleanup' = [cleanup EXCEPT ![c] = "Queued"]
    /\ finQ' = IF After THEN finQ ELSE Append(finQ, c)
    /\ UNCHANGED <<active, dbStalled>> /\ FinalizerOnly

Take(c) ==
    /\ cleanup[c] = "Queued"
    /\ DbBlockers(c) = {}
    /\ IF After THEN finQ' = finQ ELSE finQ # <<>> /\ Head(finQ) = c /\ finQ' = Tail(finQ)
    /\ active' = active \cup {c}
    /\ cleanup' = [cleanup EXCEPT ![c] = "DbWait"]
    /\ UNCHANGED dbStalled /\ FinalizerOnly

StallDb(c) ==
    /\ c \in Stuck
    /\ c \in active
    /\ c \notin dbStalled
    /\ dbStalled' = dbStalled \cup {c}
    /\ UNCHANGED <<finQ, active, cleanup>> /\ FinalizerOnly

DbDone(c) ==
    /\ c \in active
    /\ c \notin dbStalled
    /\ active' = active \ {c}
    /\ cleanup' = [cleanup EXCEPT ![c] = "Done"]
    /\ UNCHANGED <<finQ, dbStalled>> /\ FinalizerOnly

ReceiptOnly == UNCHANGED <<writing, commit, follow, ioStalled, clear, unknown, finQ, active,
                           cleanup, dbStalled, sibling>>

Receipt ==
    /\ receipt = "Idle"
    /\ receipt' = IF sibling \in Rivals THEN "Refused" ELSE "Accepted"
    /\ UNCHANGED notice /\ ReceiptOnly

Notice ==
    /\ receipt = "Refused"
    /\ ~notice
    /\ notice' = TRUE
    /\ UNCHANGED receipt /\ ReceiptOnly

Next ==
    \/ \E c \in Channels :
          \/ Arrive(c) \/ Lock(c) \/ StallIo(c) \/ Publish(c)
          \/ FollowArrive(c) \/ FollowLock(c) \/ FollowPublish(c)
          \/ ClearTry(c) \/ ClearAdmit(c) \/ ClearBusy(c)
          \/ Submit(c) \/ Take(c) \/ StallDb(c) \/ DbDone(c)
    \/ Receipt
    \/ Notice

Free == Channels \ Stuck

Fair ==
    /\ \A c \in Free : WF_vars(Lock(c)) /\ WF_vars(Publish(c)) /\ WF_vars(Submit(c))
                       /\ WF_vars(Take(c)) /\ WF_vars(DbDone(c))

Spec == Init /\ [][Next]_vars /\ Fair

NoCrossChannelIoWait ==
    \A c \in Channels : commit[c] = "Want" => (IoBlockers(c) \ {c}) \cap ioStalled = {}

NoCrossChannelDbWait ==
    \A c \in Channels : cleanup[c] = "Queued" => (DbBlockers(c) \ {c}) \cap dbStalled = {}

ClearCountKnown == \A c \in Channels : clear[c] = "Done" => ~unknown[c]

NoOvertakeUncommitted == \A c \in Channels : follow[c] = "Durable" => commit[c] = "Durable"

NoNotSentRival == receipt # "Refused"

NoFalseInputNotSent == ~notice

IndependentChannelEventuallySettles ==
    \A c \in Free :
        /\ (commit[c] = "Want") ~> (commit[c] = "Durable")
        /\ (cleanup[c] = "Queued") ~> (cleanup[c] = "Done")
=============================================================================
