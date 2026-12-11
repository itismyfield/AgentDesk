---------------------------- MODULE ChannelSettlement ----------------------------
(* Before model of native settlement: every channel's history commit takes the one shared
   history lock (cache Mutex + flock) and scans and publishes the whole file under it, and one
   finalizer actor awaits each native cleanup's DB terminal receipt in turn.
   A channel in Stuck can stall forever inside its publish/fsync or inside its DB write. *)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    Channels,
    Stuck,
    Clearers,
    None

ASSUME Stuck \subseteq Channels /\ Clearers \subseteq Channels /\ None \notin Channels

VARIABLES
    holder,       \* channel holding the shared history lock, or None
    commit,       \* first native event of a channel: Idle | Want | Writing | Durable
    follow,       \* the same channel's next event, issued while its first commit is in flight
    ioStalled,    \* channels whose publish/fsync never returns
    clear,        \* /clear custody admission: Idle | Try | Done
    unknown,      \* /clear answered with count_unknown
    finQ,         \* finalizer mailbox, FIFO
    finActive,    \* channel whose cleanup the finalizer actor is awaiting, or None
    cleanup,      \* native cleanup: Idle | Queued | DbWait | Done
    dbStalled,    \* channels whose terminal receipt DB write never returns
    sibling,      \* the NoKey attempt of the shared original: NotSent
    receipt,      \* the writer-confirmed sibling's receipt: Idle | Accepted | Refused
    notice        \* an InputNotSent notice was raised for the original

vars == <<holder, commit, follow, ioStalled, clear, unknown, finQ, finActive, cleanup,
          dbStalled, sibling, receipt, notice>>

Phases == {"Idle", "Want", "Writing", "Durable"}

TypeOK ==
    /\ holder \in Channels \cup {None}
    /\ commit \in [Channels -> Phases]
    /\ follow \in [Channels -> Phases]
    /\ ioStalled \subseteq Stuck
    /\ clear \in [Channels -> {"Idle", "Try", "Done"}]
    /\ unknown \in [Channels -> BOOLEAN]
    /\ finActive \in Channels \cup {None}
    /\ cleanup \in [Channels -> {"Idle", "Queued", "DbWait", "Done"}]
    /\ dbStalled \subseteq Stuck
    /\ sibling = "NotSent"
    /\ receipt \in {"Idle", "Accepted", "Refused"}
    /\ notice \in BOOLEAN

Init ==
    /\ holder = None
    /\ commit = [c \in Channels |-> "Idle"]
    /\ follow = [c \in Channels |-> "Idle"]
    /\ ioStalled = {}
    /\ clear = [c \in Channels |-> "Idle"]
    /\ unknown = [c \in Channels |-> FALSE]
    /\ finQ = <<>>
    /\ finActive = None
    /\ cleanup = [c \in Channels |-> "Idle"]
    /\ dbStalled = {}
    /\ sibling = "NotSent"
    /\ receipt = "Idle"
    /\ notice = FALSE

HistoryOnly == UNCHANGED <<clear, unknown, finQ, finActive, cleanup, dbStalled, sibling, receipt, notice>>

Arrive(c) ==
    /\ commit[c] = "Idle"
    /\ commit' = [commit EXCEPT ![c] = "Want"]
    /\ UNCHANGED <<holder, follow, ioStalled>> /\ HistoryOnly

Lock(c) ==
    /\ commit[c] = "Want"
    /\ holder = None
    /\ holder' = c
    /\ commit' = [commit EXCEPT ![c] = "Writing"]
    /\ UNCHANGED <<follow, ioStalled>> /\ HistoryOnly

StallIo(c) ==
    /\ c \in Stuck
    /\ holder = c
    /\ c \notin ioStalled
    /\ ioStalled' = ioStalled \cup {c}
    /\ UNCHANGED <<holder, commit, follow>> /\ HistoryOnly

Publish(c) ==
    /\ commit[c] = "Writing"
    /\ c \notin ioStalled
    /\ holder' = None
    /\ commit' = [commit EXCEPT ![c] = "Durable"]
    /\ UNCHANGED <<follow, ioStalled>> /\ HistoryOnly

FollowArrive(c) ==
    /\ commit[c] = "Writing"
    /\ follow[c] = "Idle"
    /\ follow' = [follow EXCEPT ![c] = "Want"]
    /\ UNCHANGED <<holder, commit, ioStalled>> /\ HistoryOnly

FollowLock(c) ==
    /\ follow[c] = "Want"
    /\ holder = None
    /\ holder' = c
    /\ follow' = [follow EXCEPT ![c] = "Writing"]
    /\ UNCHANGED <<commit, ioStalled>> /\ HistoryOnly

FollowPublish(c) ==
    /\ follow[c] = "Writing"
    /\ c \notin ioStalled
    /\ holder' = None
    /\ follow' = [follow EXCEPT ![c] = "Durable"]
    /\ UNCHANGED <<commit, ioStalled>> /\ HistoryOnly

ClearTry(c) ==
    /\ c \in Clearers
    /\ clear[c] = "Idle"
    /\ clear' = [clear EXCEPT ![c] = "Try"]
    /\ UNCHANGED <<holder, commit, follow, ioStalled, unknown, finQ, finActive, cleanup,
                   dbStalled, sibling, receipt, notice>>

ClearAdmit(c) ==
    /\ clear[c] = "Try"
    /\ holder \in {None, c}
    /\ clear' = [clear EXCEPT ![c] = "Done"]
    /\ UNCHANGED <<holder, commit, follow, ioStalled, unknown, finQ, finActive, cleanup,
                   dbStalled, sibling, receipt, notice>>

ClearBusy(c) ==
    /\ clear[c] = "Try"
    /\ holder \notin {None, c}
    /\ clear' = [clear EXCEPT ![c] = "Done"]
    /\ unknown' = [unknown EXCEPT ![c] = TRUE]
    /\ UNCHANGED <<holder, commit, follow, ioStalled, finQ, finActive, cleanup,
                   dbStalled, sibling, receipt, notice>>

FinalizerOnly == UNCHANGED <<holder, commit, follow, ioStalled, clear, unknown, sibling, receipt, notice>>

Submit(c) ==
    /\ commit[c] = "Durable"
    /\ cleanup[c] = "Idle"
    /\ cleanup' = [cleanup EXCEPT ![c] = "Queued"]
    /\ finQ' = Append(finQ, c)
    /\ UNCHANGED <<finActive, dbStalled>> /\ FinalizerOnly

Take ==
    /\ finActive = None
    /\ finQ # <<>>
    /\ finActive' = Head(finQ)
    /\ finQ' = Tail(finQ)
    /\ cleanup' = [cleanup EXCEPT ![Head(finQ)] = "DbWait"]
    /\ UNCHANGED dbStalled /\ FinalizerOnly

StallDb(c) ==
    /\ c \in Stuck
    /\ finActive = c
    /\ c \notin dbStalled
    /\ dbStalled' = dbStalled \cup {c}
    /\ UNCHANGED <<finQ, finActive, cleanup>> /\ FinalizerOnly

DbDone(c) ==
    /\ finActive = c
    /\ c \notin dbStalled
    /\ finActive' = None
    /\ cleanup' = [cleanup EXCEPT ![c] = "Done"]
    /\ UNCHANGED <<finQ, dbStalled>> /\ FinalizerOnly

ReceiptOnly == UNCHANGED <<holder, commit, follow, ioStalled, clear, unknown, finQ, finActive,
                           cleanup, dbStalled, sibling>>

\* collision::rival counts a live NoKey sibling as a possible owner of the row.
Receipt ==
    /\ receipt = "Idle"
    /\ receipt' = IF sibling = "NotSent" THEN "Refused" ELSE "Accepted"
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
          \/ Submit(c) \/ StallDb(c) \/ DbDone(c)
    \/ Take
    \/ Receipt
    \/ Notice

Free == Channels \ Stuck

Fair ==
    /\ \A c \in Free : WF_vars(Lock(c)) /\ WF_vars(Publish(c)) /\ WF_vars(Submit(c))
                       /\ WF_vars(DbDone(c))
    /\ WF_vars(Take)

Spec == Init /\ [][Next]_vars /\ Fair

NoCrossChannelIoWait ==
    \A c \in Channels : commit[c] = "Want" => ~(holder \in ioStalled /\ holder # c)

NoCrossChannelDbWait ==
    \A c \in Channels : cleanup[c] = "Queued" => ~(finActive \in dbStalled /\ finActive # c)

ClearCountKnown == \A c \in Channels : clear[c] = "Done" => ~unknown[c]

NoOvertakeUncommitted == \A c \in Channels : follow[c] = "Durable" => commit[c] = "Durable"

NoNotSentRival == receipt # "Refused"

NoFalseInputNotSent == ~notice

IndependentChannelEventuallySettles ==
    \A c \in Free :
        /\ (commit[c] = "Want") ~> (commit[c] = "Durable")
        /\ (cleanup[c] = "Queued") ~> (cleanup[c] = "Done")
=============================================================================
