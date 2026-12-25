---------------------------- MODULE ChannelSettlement ----------------------------
(* Native settlement. Before (After = FALSE): every channel's history commit takes the one
   shared history lock (cache Mutex + flock) and scans and publishes the whole file under it,
   one finalizer actor awaits each native cleanup's DB terminal receipt in turn, and a NotSent
   sibling counts as a receipt rival.
   After (After = TRUE): each channel's ChannelSettlement owns its own commit and effect work,
   one uncommitted candidate per channel, and NotSent/Abandoned siblings leave the rival set.
   A channel in Stuck can stall forever inside its publish/fsync or inside its DB write.
   StoreSpec (P3a): a channel store's I/O worker renames candidates, and a rename may stay
   visible without a confirmed flush. Before unlinks the store before joining that worker and
   reopens from the visible file at its epoch + 1; After opens a successor only after the join
   and publishes the new epoch durably before it accepts an event; one crash. *)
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
    receipt,
    notice,       \* an InputNotSent notice was raised for the original
    open,         \* a ChannelStore owns the channel's file
    epoch,        \* epoch of the newest owner
    rev,          \* committed revision in the owner's memory
    flights,      \* candidates a worker renames: [rev, epoch]
    disk,         \* the visible channel file: [rev, epoch]
    durable,      \* the channel file a crash keeps: [rev, epoch]
    high,         \* the highest revision and epoch ever durable
    used,         \* epochs handed to owners so far
    reused,       \* an owner got an epoch an earlier owner had
    crashed       \* the one process crash happened

VARIABLES ack, replaced, sent
VARIABLES ledger, staged, refused, restarted
VARIABLE caseState

keyVars == <<ack, replaced, sent>>
diskVars == <<open, epoch, rev, flights, disk, durable, high, used, reused, crashed>>
drainVars == <<ledger, staged, refused, restarted>>

ioVars == <<diskVars, keyVars>>
storeVars == <<ioVars, drainVars>>

oldVars == <<writing, commit, follow, ioStalled, clear, unknown, finQ, active, cleanup,
             dbStalled, sibling, receipt, notice>>

legacyVars == <<oldVars, storeVars>>

vars == <<legacyVars, caseState>>

MaxRev == 2

MaxEpoch == 3

Max(a, b) == IF a >= b THEN a ELSE b

Snap == [rev : 0..MaxRev, epoch : 1..MaxEpoch]

Phases == {"Idle", "Want", "Writing", "Durable"}

Unresolved == {"Planned", "Bound", "Keyed", "Receipted", "Barriered"}

IoBlockers(c) == IF After THEN writing \cap {c} ELSE writing

DbBlockers(c) == IF After THEN active \cap {c} ELSE active

Rivals == IF After THEN Unresolved ELSE Unresolved \cup {"NotSent", "Abandoned"}

Proofs == {"NativeReceipt", "ForeignInterrupt"}

Claims == Proofs \cup {"ForeignPrompt"}

Owners(kind) == IF kind = "NativeReceipt" THEN {"own", "other"} ELSE {"own"}

Original == <<1, 2>>
Retries == {<<2>>, <<3, 2>>}
StoredUnits == {Original} \cup Retries
Plans(saved) == {unit \in StoredUnits \cup {<<2, 1>>, <<1, 3>>} : unit = saved}

Rival(phase, comparison) ==
    phase \in Rivals /\ comparison \in {"Equal", "Incomparable"}

Closers == [kind : Claims, run : 1..2, ownEnd : 0..1, closerEnd : {0, 3}]

Verified(proof) ==
    /\ proof.ownEnd = 1 /\ proof.closerEnd = 3
    /\ proof.kind # "NativeReceipt" \/ proof.run = 1

CancelRange(proof) ==
    IF proof.kind \in Proofs THEN <<proof.ownEnd, proof.closerEnd>> ELSE <<>>

Inputs(unit) == {unit[i] : i \in DOMAIN unit}

Available(unit, held) == \A old \in held : Inputs(unit) \cap Inputs(old) = {}

SingleOwner(held) ==
    \A input \in 1..3 : Cardinality({unit \in held : input \in Inputs(unit)}) <= 1

EvidencePreserved ==
    /\ SingleOwner(receipt.keys) /\ SingleOwner(receipt.delivered)
    /\ receipt.unit \in StoredUnits \cup {<<>>}
    /\ After => (Rival("Keyed", "Incomparable") /\ ~Rival("Keyed", "Different"))
    /\ receipt.phase \in {"Idle", "Planned", "Keyed", "Replanned", "Refused", "Receipted", "Barriered", "OutcomeCommitted", "CleanupDone"}
    /\ receipt.phase \in {"Barriered", "OutcomeCommitted", "CleanupDone"} =>
         /\ receipt.barrier = receipt.original
         /\ Verified(receipt.barrier)
         /\ receipt.owners = Owners(receipt.original.kind)
         /\ receipt.phase # "Barriered" =>
              /\ receipt.original.kind \in Proofs
              /\ receipt.outcome = "Cancelled"
              /\ receipt.range = receipt.requested
              /\ receipt.range = CancelRange(receipt.original)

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
    /\ EvidencePreserved
    /\ notice \in BOOLEAN
    /\ open \in [Channels -> BOOLEAN]
    /\ epoch \in [Channels -> 1..MaxEpoch]
    /\ rev \in [Channels -> 0..MaxRev]
    /\ flights \in [Channels -> SUBSET Snap]
    /\ disk \in [Channels -> Snap]
    /\ durable \in [Channels -> Snap]
    /\ high \in [Channels -> Snap]
    /\ used \in [Channels -> SUBSET (1..MaxEpoch)]
    /\ reused \in [Channels -> BOOLEAN]
    /\ crashed \in BOOLEAN
    /\ ack \in [Channels -> 0..MaxEpoch]
    /\ replaced \subseteq Channels
    /\ sent \in [Channels -> [count : 0..2, live : BOOLEAN, synced : BOOLEAN, current : BOOLEAN, committed : BOOLEAN]]
    /\ caseState.lane \in {"Base", "Effects", "Clear", "Stop", "Boot", "Source", "SameChannelOutOfOrderBind"}
    /\ caseState.owner \in {1, 2}
    /\ caseState.clearFence \in {"None", "Staged", "Durable"}
    /\ caseState.turnOutcome \in {"None", "Executed", "Cancelled"}
    /\ caseState.completionCount \in 0..1
    /\ caseState.removalCount \in 0..2

Imported == {1, 2}

CandidateCap == 3

ReceiptSpace(ids) == Cardinality(ids) + Cardinality(ids \cap {1})

Footprint(s) == Cardinality(s.debt) + Cardinality(s.bound) + ReceiptSpace(s.rows)
                + Cardinality(s.sources \ Imported)

CompletionReserve(s) == Cardinality(s.debt \ s.bound) + ReceiptSpace(s.debt \ s.rows)

FitsNormal(s) == Cardinality(s.debt) <= 1 /\ Footprint(s) + CompletionReserve(s) <= CandidateCap

MigrationQuota == 2 * Cardinality(Imported) + ReceiptSpace(Imported)

DrainInit ==
    /\ \E bound \in {{}, {1}} :
          ledger = [debt |-> Imported, bound |-> bound, rows |-> {}, settled |-> {}, sources |-> Imported,
                    frozen |-> IF After THEN Imported ELSE {}, quota |-> IF After THEN MigrationQuota ELSE 0]
    /\ staged = {}
    /\ refused = FALSE
    /\ restarted = FALSE

BaseInit ==
    /\ DrainInit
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
    /\ receipt = [unit |-> <<>>, keys |-> {}, delivered |-> {}, phase |-> "Idle", original |-> "", barrier |-> "", owners |-> {},
                  requested |-> <<>>, range |-> <<>>, outcome |-> ""]
    /\ notice = FALSE
    /\ open = [c \in Channels |-> TRUE]
    /\ epoch = [c \in Channels |-> 1]
    /\ rev = [c \in Channels |-> 0]
    /\ flights = [c \in Channels |-> {}]
    /\ disk = [c \in Channels |-> [rev |-> 0, epoch |-> 1]]
    /\ durable = [c \in Channels |-> [rev |-> 0, epoch |-> 1]]
    /\ high = [c \in Channels |-> [rev |-> 0, epoch |-> 1]]
    /\ used = [c \in Channels |-> {1}]
    /\ reused = [c \in Channels |-> FALSE]
    /\ crashed = FALSE
    /\ ack = [c \in Channels |-> 0]
    /\ replaced = {}
    /\ sent = [c \in Channels |-> [count |-> 0, live |-> TRUE, synced |-> TRUE, current |-> TRUE, committed |-> TRUE]]


NewCase(lane) ==
    [lane |-> lane, owner |-> 1, effect |-> "Pending", acked |-> FALSE, badAck |-> FALSE,
     successorChanged |-> FALSE, wake |-> FALSE, wokeDuringClear |-> FALSE,
     clearFence |-> "None", clearRestarted |-> FALSE, turnOutcome |-> "None",
     completionCount |-> 0, lateCompletion |-> FALSE, removed |-> FALSE,
     queued |-> {"captured", "successor"}, removalCount |-> 0, hostResult |-> "Unknown", selector |-> "Current",
     clearDone |-> FALSE, permit |-> 1, queueSlot |-> 1, controlUsed |-> FALSE,
     stopEnded |-> FALSE, bootCase |-> "Fresh", joined |-> FALSE,
     plan |-> "Unchecked", gate |-> "Unchecked", confirmed |-> FALSE, detail |-> "None"]

Init == BaseInit /\ caseState = NewCase("Base")

SourceInit ==
    [through |-> 0, pending |-> TRUE, grant |-> {}, release |-> {}, bound |-> {},
     floor |-> 0, rows |-> {<<1, 1>>}, late |-> FALSE, restart |-> "Live"]

ProjectionInit == [row |-> "Unchecked", proof |-> "None", restart |-> FALSE]

OwnerInit ==
    /\ BaseInit
    /\ \/ \E lane \in {"Base", "Clear", "Stop"} : caseState = NewCase(lane)
       \/ caseState = [NewCase("Effects") EXCEPT !.detail = ProjectionInit]
       \/ After /\ caseState = [NewCase("Source") EXCEPT !.detail = SourceInit]

FirstBoot == {"Fresh", "Unsubmitted", "LegacyPending", "LegacyUnmatched", "LegacyUnreadable"}
ForwardBoot == {"Activated", "ActivatedOwes"}
BootCases == FirstBoot \cup ForwardBoot \cup {"BeforeSave", "Prepared", "VisibleOnly",
                                             "Damaged", "WrongRoot", "WrongLineage"}

BootInit ==
    /\ BaseInit
    /\ \/ caseState = NewCase("Base")
       \/ \E evidence \in BootCases :
              caseState = [NewCase("Boot") EXCEPT !.bootCase = evidence,
                  !.detail = [saved |-> IF evidence = "ActivatedOwes" THEN {"effect"} ELSE {},
                              loaded |-> {}, queued |-> evidence = "Unsubmitted"]]


RetireProjection ==
    /\ caseState.effect = "Receipt"
    /\ LET row == caseState.detail.row IN
        \/ /\ row = "Unchecked"
           /\ \E seen \in {"Exact", "Successor", "Missing", "ForeignArchive"} :
                 caseState' = [caseState EXCEPT !.detail.row = seen]
        \/ /\ row = "Exact"
           /\ caseState' = [caseState EXCEPT !.detail.row = "Visible"]
        \/ /\ row = "Visible"
           /\ caseState' = [caseState EXCEPT !.detail.row = "Archive"]
        \/ /\ row \in {"Archive", "Successor"}
           /\ caseState' = [caseState EXCEPT !.effect = "Projection", !.detail.proof = row]
        \/ /\ row \in {"Missing", "ForeignArchive"}
           /\ caseState' = [caseState EXCEPT !.effect = "Held"]

ProjectionCrash ==
    /\ ~caseState.detail.restart
    /\ caseState.effect \in {"Receipt", "Projection"}
    /\ LET row == caseState.detail.row IN
          \E saved \in IF row = "Visible" THEN {"Exact", "Visible"} ELSE {row} :
                caseState' = [caseState EXCEPT !.detail.restart = TRUE, !.detail.row = saved]

EffectProgress ==
    \/ /\ caseState.effect = "Pending"
       /\ caseState' = [caseState EXCEPT !.effect = "Receipt"]
    \/ RetireProjection
    \/ ProjectionCrash
    \/ /\ caseState.effect = "Projection"
       /\ caseState.detail.row = "Archive"
       /\ caseState' = [caseState EXCEPT !.detail.row = "Discarded"]
    \/ /\ caseState.effect = "Projection"
       /\ caseState.detail.row \in {"Discarded", "Successor"}
       /\ caseState' = [caseState EXCEPT !.effect = "Lease"]

SuccessorArrives ==
    /\ caseState.owner = 1
    /\ caseState.effect = "Lease"
    /\ caseState' = [caseState EXCEPT !.owner = 2]

EffectAck ==
    /\ caseState.effect = "Lease"
    /\ ~caseState.acked
    /\ \E proof \in {"Exact", "OldEpoch", "OtherRevision", "OtherDigest", "OtherClaim", "Unsynced"} :
          /\ After => (caseState.owner = 1 /\ proof = "Exact")
          /\ caseState' = [caseState EXCEPT !.acked = TRUE, !.badAck = proof # "Exact",
                              !.successorChanged = caseState.owner # 1]

EffectWake ==
    /\ ~caseState.wake
    /\ IF After THEN caseState.effect = "Lease" /\ caseState.acked /\ caseState.owner = 1
                      /\ caseState.clearFence # "Durable" /\ caseState.detail.proof = "Archive"
                 ELSE caseState.effect \in {"Receipt", "Projection", "Lease"}
    /\ caseState' = [caseState EXCEPT !.wake = TRUE,
                           !.wokeDuringClear = caseState.clearFence = "Durable"]

CommitFirstOutcome ==
    /\ caseState.turnOutcome = "None"
    /\ \E outcome \in {"Executed", "Cancelled"} :
          /\ outcome = "Cancelled" => caseState.clearFence = "Durable"
          /\ caseState' = [caseState EXCEPT !.turnOutcome = outcome]

CommitClearFence ==
    \/ /\ caseState.clearFence = "None"
       /\ caseState' = [caseState EXCEPT !.clearFence = "Staged"]
    \/ /\ caseState.clearFence = "Staged"
       /\ caseState' = [caseState EXCEPT !.clearFence = "Durable"]

RestartClear ==
    /\ ~caseState.clearRestarted
    /\ caseState.clearFence # "None"
    /\ caseState' = [caseState EXCEPT !.clearRestarted = TRUE, !.clearFence =
                       IF caseState.clearFence = "Staged" THEN "None" ELSE "Durable"]

LateCompletion ==
    /\ ~After
    /\ ~caseState.lateCompletion
    /\ caseState.turnOutcome = "Cancelled"
    /\ caseState' = [caseState EXCEPT !.lateCompletion = TRUE]

ClearRetainedEffects ==
    /\ caseState.turnOutcome = "Executed"
    /\ caseState.completionCount = 0
    /\ caseState' = [caseState EXCEPT !.completionCount = 1]

ClearRemove ==
    /\ ~caseState.removed
    /\ After => (caseState.clearFence = "Durable" /\ caseState.turnOutcome # "None"
                /\ (caseState.turnOutcome = "Executed" => caseState.completionCount = 1))
    /\ \E ids \in SUBSET caseState.queued :
           \E count \in {0, Cardinality(ids)} :
               /\ After => (ids = {"captured"} /\ count = 1)
               /\ caseState' = [caseState EXCEPT !.removed = TRUE, !.removalCount = count,
                                     !.queued = @ \ ids]

ClearHostAck ==
    /\ caseState.clearFence = "Durable"
    /\ caseState.hostResult = "Unknown"
    /\ caseState' = [caseState EXCEPT !.hostResult = "Ended"]

ClearSelector ==
    /\ caseState.removed
    /\ caseState.selector = "Current"
    /\ caseState' = [caseState EXCEPT !.selector = "Reset"]

LateSelector ==
    /\ ~After
    /\ caseState.selector = "Reset"
    /\ caseState' = [caseState EXCEPT !.selector = "Resurrected"]

FinishClear ==
    /\ caseState.removed
    /\ ~caseState.clearDone
    /\ After => (caseState.removalCount = 1 /\ caseState.hostResult = "Ended"
                 /\ caseState.selector = "Reset")
    /\ caseState' = [caseState EXCEPT !.clearDone = TRUE]

ForegroundReplacement ==
    /\ caseState.owner = 1
    /\ ~caseState.controlUsed
    /\ caseState' = [caseState EXCEPT !.owner = 2]

ReplaceQueuedInput ==
    /\ caseState.queueSlot = 1
    /\ ~caseState.controlUsed
    /\ caseState' = [caseState EXCEPT !.queueSlot = 2]

UsePermit ==
    /\ ~caseState.controlUsed
    /\ \E kind \in {"CancelQueued", "Stop", "Terminate"} :
       \E result \in {"Ended", "ProviderAlive", "Unknown"} :
           /\ LET exact == IF kind = "CancelQueued" THEN caseState.queueSlot = 1
                              ELSE caseState.owner = caseState.permit
                  accepted == ~After \/ exact
                  ended == accepted /\ kind = "Terminate" /\ (~After \/ result = "Ended")
              IN caseState' = [caseState EXCEPT !.controlUsed = TRUE, !.hostResult = result,
                                 !.successorChanged = accepted /\ ~exact, !.stopEnded = ended]

Grant(target, start, digest) == {<<target, start, digest>>}

SourceHandoff ==
    LET src == caseState.detail IN
        \/ /\ src.through = 0
           /\ caseState' = [caseState EXCEPT !.detail.through = 2]
        \/ /\ src.pending
           /\ caseState' = [caseState EXCEPT !.detail.pending = FALSE]
        \/ /\ src.grant = {}
           /\ src.through = 2 /\ ~src.pending
           /\ \E start, digest \in 1..2 :
                 /\ start >= src.through /\ digest = 1
                 /\ caseState' = [caseState EXCEPT !.detail.grant = Grant(2, start, digest)]
        \/ /\ src.grant # {} /\ src.release = {}
           /\ ~src.pending /\ src.grant = Grant(2, src.through, 1)
           /\ caseState' = [caseState EXCEPT !.detail.release = src.grant]
        \/ /\ src.bound = {} /\ src.release # {}
           /\ \E target, start, digest \in 1..2 :
                 /\ Grant(target, start, digest) = src.release
                 /\ caseState' = [caseState EXCEPT !.detail.bound = Grant(target, start, digest),
                                                 !.detail.floor = src.through]

SourceReceipt ==
    LET src == caseState.detail IN
        /\ src.through # 0
        /\ \E owner, start \in 1..2 :
              /\ IF owner = 1 THEN src.release = {} /\ start + 1 <= src.through
                              ELSE src.bound # {} /\ start >= src.floor
              /\ caseState' = [caseState EXCEPT !.detail.rows = @ \cup {<<owner, start>>},
                                    !.detail.late = @ \/ (owner = 1 /\ src.release # {})]

SourceNext ==
    \/ /\ caseState.detail.restart = "Live"
       /\ caseState' = [caseState EXCEPT !.detail.restart = "Closed"]
    \/ /\ caseState.detail.restart = "Closed"
       /\ caseState' = [caseState EXCEPT !.detail.restart = "Restored"]
    \/ /\ caseState.detail.restart # "Closed"
       /\ (SourceHandoff \/ SourceReceipt)

OwnerNext ==
    CASE caseState.lane = "Effects" -> EffectProgress \/ SuccessorArrives \/ EffectAck
                                      \/ EffectWake \/ CommitClearFence
      [] caseState.lane = "Clear" -> CommitFirstOutcome \/ CommitClearFence \/ RestartClear
                                    \/ ClearRetainedEffects \/ LateCompletion \/ ClearRemove
                                    \/ ClearHostAck \/ ClearSelector \/ LateSelector \/ FinishClear
      [] caseState.lane = "Source" -> SourceNext
      [] caseState.lane = "Stop" -> ForegroundReplacement \/ ReplaceQueuedInput \/ UsePermit
      [] OTHER -> FALSE

BootJoin ==
    /\ ~caseState.joined
    /\ caseState' = [caseState EXCEPT !.joined = TRUE, !.plan = "Unchecked"]

InterpretExisting ==
    /\ caseState.plan = "Unchecked"
    /\ LET seen == caseState.bootCase
           first == seen \in FirstBoot /\ caseState.joined
           decision == CASE seen = "LegacyPending" -> "Inherit"
                         [] seen = "LegacyUnmatched" -> "Retire"
                         [] seen \in {"Fresh", "Unsubmitted"} -> "Empty"
                         [] OTHER -> "Blocked"
           plan == CASE ~After -> IF seen \in {"VisibleOnly", "Activated", "WrongRoot", "WrongLineage"}
                                   THEN "Existing" ELSE "Legacy"
                     [] ~caseState.joined -> "Held"
                     [] seen \in ForwardBoot -> "Resume"
                     [] first /\ decision # "Blocked" -> "Activate"
                     [] OTHER -> "Held"
       IN caseState' = [caseState EXCEPT !.plan = plan,
                            !.gate = IF first THEN decision ELSE "Unchecked"]

ConfirmManifest ==
    /\ caseState.plan \in {"Activate", "Resume"}
    /\ \E flushed \in BOOLEAN :
        caseState' = [caseState EXCEPT !.confirmed = flushed,
                              !.detail.loaded = CASE ~flushed -> {}
                                                 [] caseState.plan = "Resume" -> caseState.detail.saved
                                                 [] caseState.gate = "Inherit" -> {"keyed"}
                                                 [] OTHER -> {},
                              !.plan = IF ~flushed THEN "Held"
                                      ELSE IF @ = "Resume" THEN "Existing" ELSE "First"]

BootNext == BootJoin \/ InterpretExisting \/ ConfirmManifest


HistoryOnly == UNCHANGED <<clear, unknown, finQ, active, cleanup, dbStalled, sibling, receipt, notice,
                           storeVars>>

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
                   dbStalled, sibling, receipt, notice, storeVars>>

ClearAdmit(c) ==
    /\ clear[c] = "Try"
    /\ IoBlockers(c) \subseteq {c}
    /\ clear' = [clear EXCEPT ![c] = "Done"]
    /\ UNCHANGED <<writing, commit, follow, ioStalled, unknown, finQ, active, cleanup,
                   dbStalled, sibling, receipt, notice, storeVars>>

ClearBusy(c) ==
    /\ clear[c] = "Try"
    /\ ~(IoBlockers(c) \subseteq {c})
    /\ clear' = [clear EXCEPT ![c] = "Done"]
    /\ unknown' = [unknown EXCEPT ![c] = TRUE]
    /\ UNCHANGED <<writing, commit, follow, ioStalled, finQ, active, cleanup,
                   dbStalled, sibling, receipt, notice, storeVars>>

FinalizerOnly == UNCHANGED <<writing, commit, follow, ioStalled, clear, unknown, sibling, receipt, notice,
                             storeVars>>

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
                           cleanup, dbStalled, sibling, storeVars>>

Plan ==
    /\ receipt.phase \in {"Idle", "Keyed", "Receipted"}
    /\ LET first == receipt.phase = "Idle"
           choices == IF first THEN {Original} ELSE Retries
       IN \E saved \in choices : \E unit \in Plans(saved) :
              receipt' = [receipt EXCEPT !.unit = unit,
                          !.phase = IF first THEN "Planned" ELSE "Replanned"]
    /\ UNCHANGED notice /\ ReceiptOnly

FirstKeyForPlan ==
    /\ receipt.phase \in {"Planned", "Replanned"}
    /\ Available(receipt.unit, receipt.keys)
    /\ receipt' = [receipt EXCEPT !.phase = "Keyed", !.keys = @ \cup {receipt.unit}]
    /\ UNCHANGED notice /\ ReceiptOnly

Receipt ==
    /\ receipt.phase = "Keyed" \/ (receipt.phase = "Replanned" /\ receipt.delivered # {})
    /\ Available(receipt.unit, receipt.delivered)
    /\ IF Rival(sibling, "Equal") THEN receipt' = [receipt EXCEPT !.phase = "Refused"]
          ELSE \E comparison \in {"Equal", "Incomparable", "Different"} :
                 IF Rival("Keyed", comparison) THEN UNCHANGED receipt
                 ELSE \E held \in {{"own"}, {"own", "other"}} :
                        receipt' = [receipt EXCEPT !.phase = "Receipted", !.owners = held,
                                    !.delivered = @ \cup {receipt.unit}]
    /\ UNCHANGED notice /\ ReceiptOnly

RecordBarrier ==
    /\ After /\ receipt.phase = "Receipted"
    /\ \E proof \in Closers :
          /\ receipt.owners = Owners(proof.kind)
          /\ Verified(proof)
          /\ receipt' = [receipt EXCEPT !.phase = "Barriered",
                         !.original = proof, !.barrier = proof, !.requested = CancelRange(proof)]
    /\ UNCHANGED notice /\ ReceiptOnly

CommitSuperseded ==
    /\ receipt.phase = "Barriered"
    /\ LET proof == receipt.barrier IN
          /\ proof.kind \in Proofs /\ Verified(proof)
          /\ \E span \in {<<>>, <<0, 3>>, <<1, 3>>} :
                /\ span = CancelRange(proof)
                /\ receipt' = [receipt EXCEPT !.phase = "OutcomeCommitted",
                               !.outcome = "Cancelled", !.range = span]
    /\ UNCHANGED notice /\ ReceiptOnly

AckCleanup ==
    /\ receipt.phase = "OutcomeCommitted"
    /\ receipt' = [receipt EXCEPT !.phase = "CleanupDone"]
    /\ UNCHANGED notice /\ ReceiptOnly

Notice ==
    /\ receipt.phase = "Refused"
    /\ ~notice
    /\ notice' = TRUE
    /\ UNCHANGED receipt /\ ReceiptOnly

Next ==
    \/ \E c \in Channels :
          \/ Arrive(c) \/ Lock(c) \/ StallIo(c) \/ Publish(c)
          \/ FollowArrive(c) \/ FollowLock(c) \/ FollowPublish(c)
          \/ ClearTry(c) \/ ClearAdmit(c) \/ ClearBusy(c)
          \/ Submit(c) \/ Take(c) \/ StallDb(c) \/ DbDone(c)
    \/ Plan \/ FirstKeyForPlan \/ Receipt
    \/ RecordBarrier \/ CommitSuperseded \/ AckCleanup
    \/ Notice

StoreOnly == UNCHANGED <<oldVars, drainVars>>

Issue(c) ==
    /\ open[c]
    /\ \A f \in flights[c] : f.epoch # epoch[c]
    /\ ~(disk[c].epoch = epoch[c] /\ disk[c].rev > rev[c])
    /\ rev[c] < MaxRev
    /\ flights' = [flights EXCEPT ![c] = @ \cup {[rev |-> rev[c] + 1, epoch |-> epoch[c]]}]
    /\ UNCHANGED <<open, epoch, rev, disk, durable, high, used, reused, crashed>> /\ StoreOnly

Raise(c, f) == [high EXCEPT ![c] = [rev |-> Max(@.rev, f.rev), epoch |-> Max(@.epoch, f.epoch)]]

Rename(c, f) ==
    /\ f \in flights[c]
    /\ flights' = [flights EXCEPT ![c] = @ \ {f}]
    /\ disk' = [disk EXCEPT ![c] = f]
    /\ durable' = [durable EXCEPT ![c] = f]
    /\ high' = Raise(c, f)
    /\ rev' = IF open[c] /\ f.epoch = epoch[c] THEN [rev EXCEPT ![c] = f.rev] ELSE rev
    /\ UNCHANGED <<open, epoch, used, reused, crashed>> /\ StoreOnly

SyncFail(c, f) ==
    /\ f \in flights[c]
    /\ flights' = [flights EXCEPT ![c] = @ \ {f}]
    /\ disk' = [disk EXCEPT ![c] = f]
    /\ UNCHANGED <<open, epoch, rev, durable, high, used, reused, crashed>> /\ StoreOnly

FailRename(c, f) ==
    /\ f \in flights[c]
    /\ flights' = [flights EXCEPT ![c] = @ \ {f}]
    /\ UNCHANGED <<open, epoch, rev, disk, durable, high, used, reused, crashed>> /\ StoreOnly

Close(c) ==
    /\ open[c]
    /\ After => flights[c] = {}
    /\ open' = [open EXCEPT ![c] = FALSE]
    /\ UNCHANGED <<epoch, rev, flights, disk, durable, high, used, reused, crashed>> /\ StoreOnly

Reopen(c) ==
    /\ ~open[c]
    /\ disk[c].epoch < MaxEpoch
    /\ LET next == disk[c].epoch + 1
           now == [rev |-> disk[c].rev, epoch |-> next]
       IN /\ open' = [open EXCEPT ![c] = TRUE]
          /\ epoch' = [epoch EXCEPT ![c] = next]
          /\ rev' = [rev EXCEPT ![c] = disk[c].rev]
          /\ reused' = [reused EXCEPT ![c] = @ \/ next \in used[c]]
          /\ used' = [used EXCEPT ![c] = @ \cup {next}]
          /\ IF After
                THEN /\ disk' = [disk EXCEPT ![c] = now]
                     /\ durable' = [durable EXCEPT ![c] = now]
                     /\ high' = Raise(c, now)
                ELSE UNCHANGED <<disk, durable, high>>
    /\ UNCHANGED <<flights, crashed>> /\ StoreOnly

Crash ==
    /\ ~crashed
    /\ crashed' = TRUE
    /\ open' = [c \in Channels |-> FALSE]
    /\ flights' = [c \in Channels |-> {}]
    /\ disk' = durable
    /\ UNCHANGED <<epoch, rev, durable, high, used, reused>> /\ StoreOnly

StoreNext ==
    \/ \E c \in Channels :
          \/ Issue(c) \/ Close(c) \/ Reopen(c)
          \/ \E f \in flights[c] : Rename(c, f) \/ SyncFail(c, f) \/ FailRename(c, f)
    \/ Crash

StoreSpec ==
    /\ BootInit
    /\ [][IF caseState.lane = "Base"
           THEN StoreNext /\ UNCHANGED <<keyVars, caseState>>
           ELSE BootNext /\ UNCHANGED legacyVars]_vars

PendingKey(c) == \E f \in flights[c] : f.rev = MaxRev

ReplaceReservation(c) ==
    /\ c \notin replaced
    /\ PendingKey(c) \/ ack[c] # 0
    /\ replaced' = replaced \cup {c}
    /\ UNCHANGED <<diskVars, ack, sent>> /\ StoreOnly

FirstKey(c) ==
    /\ open[c]
    /\ PendingKey(c) \/ ack[c] # 0
    /\ sent[c].count < 2
    /\ After => (ack[c] = epoch[c] /\ rev[c] = MaxRev /\ c \notin replaced /\ sent[c].count = 0)
    /\ sent' = [sent EXCEPT ![c] = [count |-> @.count + 1, live |-> c \notin replaced,
                    synced |-> durable[c].rev = MaxRev, current |-> ack[c] = epoch[c],
                    committed |-> rev[c] = MaxRev /\ flights[c] = {}]]
    /\ UNCHANGED <<diskVars, ack, replaced>> /\ StoreOnly

PermitNext ==
    \/ /\ StoreNext
       /\ ack' = [c \in Channels |-> IF open[c] /\ rev[c] < MaxRev /\ rev'[c] = MaxRev
                                          THEN durable'[c].epoch ELSE ack[c]]
       /\ UNCHANGED <<replaced, sent>>
    \/ \E c \in Channels : ReplaceReservation(c) \/ FirstKey(c)

PermitSpec ==
    /\ BootInit
    /\ [][IF caseState.lane = "Base"
           THEN PermitNext /\ UNCHANGED caseState
           ELSE BootNext /\ UNCHANGED legacyVars]_vars

NoKeyBeforeDurableIntent ==
    \A c \in Channels : sent[c].count <= 1 /\ sent[c].live /\ sent[c].synced

DrainLimit(s) == IF s.quota = 0 THEN CandidateCap ELSE s.quota

Finish(s) == IF FitsNormal(s) THEN [s EXCEPT !.frozen = {}, !.quota = 0] ELSE s

Stage(s) ==
    /\ staged = {}
    /\ UNCHANGED <<ledger, restarted, oldVars, ioVars>>
    /\ IF Footprint(s) <= DrainLimit(ledger)
          THEN /\ staged' = {Finish(s)}
               /\ UNCHANGED refused
          ELSE /\ refused' = TRUE
               /\ UNCHANGED staged

DrainSettle ==
    \E i \in ledger.debt :
        \/ /\ i \in ledger.rows \/ (i = 2 /\ i \notin ledger.bound)
           /\ Stage([ledger EXCEPT !.debt = @ \ {i}, !.bound = @ \ {i},
                                   !.rows = @ \ {i}, !.settled = @ \cup {i}])
        \/ /\ i \notin ledger.bound
           /\ i \in ledger.sources
           /\ ledger.quota > 0 => i \in ledger.frozen
           /\ Stage([ledger EXCEPT !.bound = @ \cup {i}])
        \/ /\ i \in ledger.bound \ ledger.rows
           /\ Stage([ledger EXCEPT !.rows = @ \cup {i}])

DrainBind ==
    /\ ~FitsNormal(ledger)
    /\ ledger.frozen = {}
    /\ 3 \notin ledger.sources
    /\ Stage([ledger EXCEPT !.sources = @ \cup {3}])

DrainPublish ==
    /\ staged # {}
    /\ ledger' \in staged
    /\ staged' = {}
    /\ UNCHANGED <<refused, restarted, oldVars, ioVars>>

DrainRestart ==
    /\ ~restarted
    /\ restarted' = TRUE
    /\ staged' = {}
    /\ UNCHANGED <<ledger, refused, oldVars, ioVars>>

DrainSpec ==
    /\ Init
    /\ [][(DrainSettle \/ DrainBind \/ DrainPublish \/ DrainRestart) /\ UNCHANGED caseState]_vars
    /\ WF_legacyVars(DrainSettle)
    /\ WF_legacyVars(DrainPublish)

NoDebtLost ==
    \A s \in staged \cup {ledger} :
        /\ s.debt \cup s.settled = Imported
        /\ s.debt \cap s.settled = {}
        /\ s.rows \subseteq s.bound
        /\ s.bound \subseteq s.debt
        /\ Footprint(s) <= DrainLimit(s)

NoNewDrainSource == ledger.sources = Imported

NoHeldCompletion == ~refused

FrozenAcrossRestart ==
    restarted /\ ~FitsNormal(ledger) => ledger.quota = MigrationQuota /\ ledger.frozen = Imported

NormalInSameSnapshot ==
    \A s \in staged \cup {ledger} : FitsNormal(s) => s.quota = 0 /\ s.frozen = {}

DrainReachesNormal == <>(FitsNormal(ledger) /\ ledger.debt = {})

Free == Channels \ Stuck

Fair ==
    /\ \A c \in Free : WF_legacyVars(Lock(c)) /\ WF_legacyVars(Publish(c)) /\ WF_legacyVars(Submit(c))
                       /\ WF_legacyVars(Take(c)) /\ WF_legacyVars(DbDone(c))

Spec ==
    /\ OwnerInit
    /\ [][IF caseState.lane = "Base"
           THEN Next /\ UNCHANGED caseState
           ELSE OwnerNext /\ UNCHANGED legacyVars]_vars
    /\ Fair

NoCrossChannelIoWait ==
    \A c \in Channels : commit[c] = "Want" => (IoBlockers(c) \ {c}) \cap ioStalled = {}

NoCrossChannelDbWait ==
    \A c \in Channels : cleanup[c] = "Queued" => (DbBlockers(c) \ {c}) \cap dbStalled = {}

ClearCountKnown ==
    /\ \A c \in Channels : clear[c] = "Done" => ~unknown[c]
    /\ caseState.clearDone => (caseState.removed /\ caseState.removalCount = 1
                              /\ caseState.hostResult = "Ended"
                              /\ caseState.selector = "Reset")

NoOvertakeUncommitted ==
    \A c \in Channels : sent[c].committed /\ (follow[c] = "Durable" => commit[c] = "Durable")

NoNotSentRival == receipt.phase # "Refused"

NoFalseInputNotSent == ~notice

IndependentChannelEventuallySettles ==
    \A c \in Free :
        /\ (commit[c] = "Want") ~> (commit[c] = "Durable")
        /\ (cleanup[c] = "Queued") ~> (cleanup[c] = "Done")
DurableRevisionNeverRegresses == \A c \in Channels : durable[c].rev = high[c].rev

NoOldEpochMutation == \A c \in Channels : durable[c].epoch = high[c].epoch /\ sent[c].current

NoEpochReuse == \A c \in Channels : ~reused[c]

CommittedIsDurable == \A c \in Channels : open[c] => rev[c] <= durable[c].rev

NoSuccessorOpenBeforePriorWorkerJoined ==
    \A c \in Channels : open[c] => \A f \in flights[c] : f.epoch = epoch[c]

NoOldAckChangesSuccessor == caseState.lane = "Effects" => ~caseState.successorChanged

EffectAckIsExact == ~caseState.badAck

WakeOnlyAfterReceiptProjectionLease ==
    caseState.wake => caseState.effect = "Lease" /\ caseState.acked /\ ~caseState.wokeDuringClear
                      /\ caseState.detail.proof = "Archive"

NoClearRemovalBeforeFence ==
    caseState.removed => caseState.clearFence = "Durable"

ClearPreservesFirstOutcome ==
    /\ ~caseState.lateCompletion
    /\ caseState.completionCount > 0 => caseState.turnOutcome = "Executed"
    /\ caseState.removed /\ caseState.turnOutcome = "Executed" => caseState.completionCount = 1

ClearDoesNotResurrect == caseState.selector # "Resurrected"

ClearKeepsSuccessorInput == "successor" \in caseState.queued

StalePermitNeverControlsSuccessor == caseState.lane = "Stop" => ~caseState.successorChanged

StopRequiresVerifiedEnd == caseState.stopEnded => caseState.hostResult = "Ended"

BootOnlyOpensDurableExisting ==
    caseState.plan = "Existing" =>
       caseState.bootCase \in ForwardBoot /\ caseState.joined /\ caseState.confirmed

NoLegacyRestartDuringAdoption == caseState.plan # "Legacy"

FirstActivationOwnsPending ==
    /\ caseState.plan = "First" =>
          /\ caseState.confirmed /\ caseState.joined /\ caseState.bootCase \in FirstBoot
          /\ caseState.detail.loaded = IF caseState.bootCase = "LegacyPending" THEN {"keyed"} ELSE {}
    /\ caseState.bootCase = "Unsubmitted" => caseState.detail.queued
    /\ caseState.bootCase = "LegacyUnreadable" => caseState.plan \in {"Unchecked", "Held"}
    /\ caseState.bootCase \in {"LegacyPending", "LegacyUnmatched"} /\ caseState.joined =>
          /\ caseState.plan \in {"Unchecked", "Activate", "First", "Held"}
          /\ caseState.plan = "Held" => caseState.gate \in {"Inherit", "Retire"} /\ ~caseState.confirmed
          /\ caseState.plan = "First" =>
                 caseState.gate = IF caseState.bootCase = "LegacyPending" THEN "Inherit" ELSE "Retire"

ForwardBootKeepsDebt ==
    caseState.bootCase \in ForwardBoot =>
        /\ caseState.gate = "Unchecked"
        /\ caseState.confirmed => caseState.plan = "Existing"
        /\ caseState.plan = "Existing" /\ caseState.bootCase = "ActivatedOwes" =>
              caseState.detail.loaded = {"effect"}

ProjectionProofThroughAck ==
    caseState.lane = "Effects" =>
       LET p == caseState.detail IN
          /\ p.row = "Discarded" => p.proof = "Archive"
          /\ caseState.effect \in {"Projection", "Lease"} =>
               \/ p.proof = "Archive" /\ p.row \in {"Archive", "Discarded"}
               \/ p.proof = "Successor" /\ p.row = "Successor"
          /\ caseState.effect = "Lease" => p.row \in {"Discarded", "Successor"}

SourceReleaseIsExact ==
    caseState.lane = "Source" =>
       LET src == caseState.detail IN
          /\ src.grant # {} => ~src.pending /\ src.through = 2 /\ src.grant = Grant(2, 2, 1)
          /\ src.release # {} => src.release = src.grant
          /\ src.bound # {} => src.bound = src.release /\ src.floor = 2

NoPriorReceiptAfterHandoff ==
    caseState.lane = "Source" =>
       LET src == caseState.detail IN
          /\ ~src.late /\ <<1, 1>> \in src.rows
          /\ src.rows \subseteq {<<1, 1>>, <<2, 2>>}
          /\ <<2, 2>> \in src.rows => src.bound # {}

HeldPhases == {"Keyed", "OutcomeCommitted"}
HeldRuns == {"old", "current"}

HeldInit ==
    /\ BaseInit
    /\ \E phases \in [HeldRuns -> HeldPhases] :
         caseState = [initial |-> phases, phase |-> phases, held |-> HeldRuns,
                      terminal |-> {}, selector |-> "old", entry |-> "Idle",
                      posted |-> {}, cleared |-> FALSE]

HeldEnter ==
    /\ caseState.entry = "Idle"
    /\ \E via \in {"End", "Boot", "Clear"} :
         caseState' = [caseState EXCEPT !.selector = "current", !.entry = via]

HeldRecover(run) ==
    LET c == caseState IN
    /\ c.entry # "Idle"
    /\ run # c.selector
    /\ c.phase[run] \in HeldPhases
    /\ IF After
       THEN caseState' = [c EXCEPT !.phase[run] = IF @ = "Keyed" THEN "OutcomeCommitted" ELSE "CleanupDone",
                                   !.held = IF c.phase[run] = "Keyed" THEN @ ELSE @ \ {run},
                                   !.terminal = IF c.phase[run] = "Keyed" THEN @ ELSE @ \cup {run}]
       ELSE /\ c.entry = "Boot"
            /\ c.phase[run] = "OutcomeCommitted"
            /\ caseState' = [c EXCEPT !.posted = @ \cup {run}, !.phase[run] = "CleanupDone",
                                       !.held = @ \ {run}, !.terminal = @ \cup {run}]

HeldRetire ==
    /\ caseState.phase["old"] = "CleanupDone"
    /\ caseState' = [caseState EXCEPT !.phase["old"] = "Retired"]

HeldClear ==
    /\ caseState.entry # "Idle"
    /\ caseState.phase["old"] \in {"CleanupDone", "Retired"}
    /\ caseState' = [caseState EXCEPT !.cleared = TRUE]

HeldStep == HeldEnter \/ (\E run \in HeldRuns : HeldRecover(run)) \/ HeldRetire \/ HeldClear

HeldSpec ==
    /\ HeldInit
    /\ [][HeldStep /\ UNCHANGED legacyVars]_vars
    /\ WF_caseState(HeldEnter)
    /\ WF_caseState(HeldRecover("old"))
    /\ WF_caseState(HeldRetire)
    /\ WF_caseState(HeldClear)

HeldProtectsCurrent ==
    LET c == caseState IN
    /\ c.selector \in c.held
    /\ c.phase[c.selector] = c.initial[c.selector]

HeldNoReinjection == caseState.held \cup caseState.terminal = HeldRuns

HeldNoNewNotice == caseState.posted = {}

EndedHeldEventuallyClears ==
    caseState.selector = "current" ~>
        (caseState.phase["old"] = "Retired" /\ "old" \notin caseState.held /\ caseState.cleared)


BindingAttempts == {1, 2}

BindingOffset == [a \in BindingAttempts |-> IF a = 1 THEN 0 ELSE 2]

BindingInit ==
    [route |-> [serial |-> 0, from |-> "None", floor |-> 0, latest |-> 0],
     phase |-> [a \in BindingAttempts |-> IF a = 1 THEN "Keyed" ELSE "Planned"], bound |-> {}, rows |-> {},
     firstBound |-> 0]

BindingCaseInit ==
    /\ BaseInit
    /\ \/ caseState = [NewCase("Source") EXCEPT !.detail = SourceInit]
       \/ caseState = [NewCase("SameChannelOutOfOrderBind") EXCEPT !.detail = BindingInit]

BindAttempt(a) ==
    /\ caseState.lane = "SameChannelOutOfOrderBind"
    /\ LET b == caseState.detail
           offset == BindingOffset[a]
       IN /\ a \notin b.bound
          /\ IF a = 1 THEN b.phase[a] = "Keyed" ELSE b.phase[a] = "Planned"
          /\ b.route.serial = 0 \/ b.route.floor <= offset
          /\ caseState' = [caseState EXCEPT !.detail.bound = @ \cup {a},
                 !.detail.firstBound = IF @ = 0 THEN a ELSE @,
                 !.detail.route = IF @.serial = 0
                     THEN [serial |-> 1, from |-> "None", floor |-> IF After THEN 0 ELSE offset, latest |-> a]
                     ELSE [@ EXCEPT !.latest = Max(@, a)]]

ResolveLater ==
    /\ caseState.lane = "SameChannelOutOfOrderBind"
    /\ 2 \in caseState.detail.bound
    /\ caseState.detail.phase[2] = "Planned"
    /\ \E result \in {"Keyed", "NotSent"} :
           caseState' = [caseState EXCEPT !.detail.phase[2] = result]

RecordBoundReceipt(a) ==
    /\ caseState.lane = "SameChannelOutOfOrderBind"
    /\ LET b == caseState.detail IN
          /\ a \in b.bound /\ b.phase[a] = "Keyed"
          /\ \E row \in IF a = 1 THEN {0} ELSE {0, 2} :
                 /\ row >= BindingOffset[a] /\ row >= b.route.floor
                 /\ \A r \in b.rows : r[2] # row
                 /\ caseState' = [caseState EXCEPT !.detail.phase[a] = "Receipted",
                                                 !.detail.rows = @ \cup {<<a, row>>}]

SameChannelOutOfOrderBind ==
    (\E a \in BindingAttempts : BindAttempt(a) \/ RecordBoundReceipt(a)) \/ ResolveLater

BindingCaseNext ==
    IF caseState.lane = "Source" THEN SourceNext ELSE SameChannelOutOfOrderBind

BindingCaseSpec ==
    /\ BindingCaseInit
    /\ [][BindingCaseNext /\ UNCHANGED legacyVars]_vars
    /\ WF_caseState(BindAttempt(1))
    /\ WF_caseState(ResolveLater)
    /\ WF_caseState(RecordBoundReceipt(1))

InitialRouteFloorIsZero ==
    caseState.lane = "SameChannelOutOfOrderBind" =>
       LET r == caseState.detail.route IN
           r.serial = 1 /\ r.from = "None" => r.floor = 0

AttemptOffsetGuardsOwnReceipt ==
    caseState.lane = "SameChannelOutOfOrderBind" =>
       LET b == caseState.detail IN
          \A r \in b.rows :
             /\ r[1] \in b.bound
             /\ r[2] >= BindingOffset[r[1]]
             /\ r[2] >= b.route.floor

LatestRouteBindingPreserved ==
    caseState.lane = "SameChannelOutOfOrderBind" =>
       LET b == caseState.detail IN
          /\ b.route.latest \in b.bound \cup {0}
          /\ \A a \in b.bound : a <= b.route.latest

EarlierPreSourceEventuallyBindsAndReceipts ==
    (caseState.lane = "SameChannelOutOfOrderBind" /\ caseState.detail.phase[1] = "Keyed") ~>
    (caseState.lane = "SameChannelOutOfOrderBind" /\ caseState.detail.phase[1] = "Receipted")

RecoveryModes == {"End", "Replace", "Boot", "NextSave", "NoObservation", "NoWriter", "NoWriteEvent", "RestFailure"}
RecoveryProofs == {"Exact", "Foreign", "Unread"}
RecoveryFallbacks == {"NoObservation", "NoWriter", "NoWriteEvent", "RestFailure"}
RecoveryWaits == {"Pending", "CommitDebt", "ReactionDebt", "AckDebt"}

RecoveryInit ==
    /\ BaseInit
    /\ \E mode \in RecoveryModes, proof \in RecoveryProofs :
         caseState = [mode |-> mode, proof |-> proof, phase |-> "Pending",
                      ready |-> FALSE, ticked |-> FALSE, terminal |-> 0,
                      reactions |-> {}, ack |-> FALSE, successor |-> "Current",
                      duplicate |-> FALSE]

RecoveryEvent ==
    LET c == caseState IN
    /\ After /\ c.phase \in RecoveryWaits /\ ~c.ready
    /\ IF c.phase = "Pending"
       THEN c.mode \notin {"NoObservation", "NoWriter"}
       ELSE c.mode = "NextSave"
    /\ caseState' = [c EXCEPT !.ready = TRUE]

RecoveryTick ==
    LET c == caseState IN
    /\ c.phase \in RecoveryWaits /\ ~c.ready
    /\ \/ ~After
       \/ c.mode \in {"NoObservation", "NoWriter"}
       \/ (c.mode = "RestFailure" /\ c.phase = "ReactionDebt")
       \/ (c.mode = "NoWriteEvent" /\ c.phase \in {"CommitDebt", "AckDebt"})
    /\ caseState' = [c EXCEPT !.ready = TRUE, !.ticked = TRUE]

RecoveryWork ==
    LET c == caseState IN
    /\ c.ready
    /\ CASE c.phase = "Pending" ->
          IF c.proof # "Exact"
          THEN caseState' = [c EXCEPT !.phase = "Held", !.ready = FALSE]
          ELSE IF c.mode \in {"NextSave", "NoWriteEvent"}
               THEN caseState' = [c EXCEPT !.phase = "CommitDebt", !.ready = FALSE]
               ELSE caseState' = [c EXCEPT !.phase = "Reaction", !.terminal = @ + 1]
       [] c.phase = "CommitDebt" ->
          caseState' = [c EXCEPT !.phase = "Reaction", !.terminal = @ + 1]
       [] c.phase = "Reaction" ->
          IF c.mode = "RestFailure"
          THEN caseState' = [c EXCEPT !.phase = "ReactionDebt", !.ready = FALSE]
          ELSE IF c.mode \in {"NextSave", "NoWriteEvent"}
               THEN caseState' = [c EXCEPT !.phase = "AckDebt", !.reactions = @ \cup {"old"},
                                          !.ready = FALSE]
               ELSE caseState' = [c EXCEPT !.phase = "Done", !.reactions = @ \cup {"old"},
                                          !.ack = TRUE, !.ready = FALSE]
       [] c.phase \in {"ReactionDebt", "AckDebt"} ->
          caseState' = [c EXCEPT !.phase = "Done", !.reactions = @ \cup {"old"},
                                 !.ack = TRUE, !.ready = FALSE]
       [] OTHER -> FALSE

RecoveryDuplicate ==
    /\ caseState.phase = "Done" /\ ~caseState.duplicate
    /\ caseState' = [caseState EXCEPT !.duplicate = TRUE]

RecoverySpec ==
    /\ RecoveryInit
    /\ [][(RecoveryEvent \/ RecoveryTick \/ RecoveryWork \/ RecoveryDuplicate) /\ UNCHANGED legacyVars]_vars
    /\ WF_caseState(RecoveryEvent)
    /\ WF_caseState(RecoveryTick)
    /\ WF_caseState(RecoveryWork)

RecoveryRequiresProof ==
    LET c == caseState IN
    /\ c.terminal > 0 => c.proof = "Exact"
    /\ c.ack => c.terminal = 1 /\ c.reactions = {"old"}

RecoveryKeepsSuccessor ==
    /\ caseState.successor = "Current"
    /\ caseState.reactions \subseteq {"old"}
    /\ caseState.terminal \in 0..1

RecoveryUsesNecessaryFallback ==
    caseState.ticked => caseState.mode \in RecoveryFallbacks

RecoveryEventuallySettles ==
    caseState.proof = "Exact" ~> (caseState.phase = "Done" /\ caseState.ack)

=============================================================================
