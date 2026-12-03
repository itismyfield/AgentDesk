--------------------------- MODULE SessionRotation ---------------------------
\* Domains and abstraction limits are traced to the entry-point table in the report.
EXTENDS Naturals, FiniteSets

CONSTANTS Modes, Fault, None

VARIABLE s
vars == <<s>>

UUIDs == {"Old", "New", "Other"}
Run(uuid, nonce) == [uuid |-> uuid, nonce |-> nonce]
Runs == {Run("Old", 1), Run("Old", 2), Run("New", 1), Run("Other", 1)}
Ops == 1..3
Source(run) == [execution |-> run, binding |-> "OldSource"]
Effects(op) == [exit |-> <<op, "exit", 1>>, launch |-> <<op, "launch", 1>>,
                seed |-> <<op, "seed", 1>>, publish |-> <<op, "publish", 1>>,
                cleanup |-> <<op, "cleanup", 1>>]
Pc == {"Idle", "Reserved", "Consumed", "Committed", "Asked", "Staged",
       "Barrier", "Done", "Released", "Cancelled", "SpentUnsent"}
Pre == {"Reserved", "Consumed", "Committed", "Asked", "Staged"}
Terminal == {"Done", "Released", "Cancelled", "SpentUnsent"}
ExitStates == {"None", "Armed", "Queued", "Issuing", "Accepted", "Cancelled",
               "Ended", "Ambiguous", "Partial"}
LaunchStates == {"None", "Armed", "Unplaced", "Located", "Proven", "OwnStart",
                 "Attached", "Seeded", "NotStartedClosed", "RejectedClosed", "Cleaned"}
Pieces == 1..2
Keys == 1..2
PostStates == {"Empty", "Prepared", "Accepted", "Unknown", "Rejected", "Confirmed"}
PollStages == {"Ordinary", "Handoff", "Final"}
DirectOrigins == {"TuiSend", "Passthrough", "Settings", "Health", "KE"}

\* An occurrence is indexed by its range in the fixed Old source. Delivery keys can vary.
EmptyOutput == [key |-> 1, derived |-> FALSE, status |-> "Empty", tries |-> 0,
                remote |-> [k \in Keys |-> 0], prepared |-> {}, deferred |-> FALSE]
NoSelection == [uuid |-> "Old", rev |-> 0, event |-> <<"Initial", 0>>, run |-> Run("Old", 1)]

Init == \E mode \in Modes:
  LET boundary == IF mode \in {"Output", "Combined"} THEN 1 ELSE 0 IN
  s = [
    mode |-> mode,
    pc |-> "Idle", op |-> 0, target |-> None, baseline |-> 0,
    pgAsk |-> [g \in UUIDs |-> 0], spent |-> [g \in UUIDs |-> 0],
    eligibleSpend |-> {}, committed |-> {}, asks |-> [g \in UUIDs |-> 0],
    permit |-> FALSE, body |-> None, bodyReceipt |-> None, prepared |-> FALSE, expired |-> FALSE, reqEnded |-> FALSE,
    turn |-> "Idle", runs |-> {Run("Old", 1)}, oldEnded |-> FALSE,
    schedule |-> mode = "Schedule", blocker |-> mode = "Blocked", addedBlocker |-> FALSE,
    hold |-> mode = "Hold", draft |-> FALSE, nativeUsed |-> FALSE,
    identity |-> None, fencedOp |-> 0, marker |-> 0, markerOwner |-> None, claimRecorded |-> FALSE,
    exit |-> "None", exitReplyLost |-> FALSE, exitCount |-> 0, exitTomb |-> FALSE, exitRecv |-> "None",
    launch |-> "None", seedCount |-> 0, launchCount |-> 0,
    launchReplyLost |-> FALSE, ownStart |-> None, composerSeed |-> FALSE,
    pg |-> NoSelection, external |-> None, selections |-> 0, cache |-> NoSelection,
    publish |-> "None", receipt |-> None, falseRead |-> "None", lateFinalize |-> FALSE,
    control |-> "Open", controlRev |-> 0, cancelled |-> FALSE, clearRow |-> FALSE,
    restart |-> "None", clearTarget |-> FALSE, notice |-> "None", noticePosts |-> 0,
    input |-> "Absent", admitted |-> FALSE, grant |-> None, firedWith |-> None, firedAt |-> None, deliveries |-> {}, deliveryCount |-> 0,
    direct |-> "None", remoteBlocked |-> FALSE,
    boot |-> "Ready", crash |-> 0, gate |-> "Open", wake |-> "None", due |-> FALSE,
    ranEmptyDue |-> FALSE, restoreWitness |-> FALSE, zeroOwnerWitness |-> FALSE,
    lostPublishWitness |-> FALSE, oldChoiceWitness |-> FALSE, cleanupWitness |-> FALSE,
    rollbackWitness |-> FALSE,
    out |-> [p \in Pieces |-> EmptyOutput],
    source |-> Source(Run("Old", 1)), observedSource |-> Source(Run("Old", 1)),
    endOffset |-> boundary, required |-> boundary, boundaryKind |-> "Ordinary",
    pollKind |-> IF boundary = 0 THEN "Ordinary" ELSE None, captured |-> 0,
    finalOffset |-> None, retired |-> FALSE, replayed |-> FALSE, replayAfterBoot |-> FALSE,
    ackLost |-> {}, tailWait |-> FALSE,
    badCut |-> FALSE, badStray |-> FALSE, badBarrier |-> FALSE,
    badSeedFirst |-> FALSE, badFinal |-> FALSE, badStaleDrain |-> FALSE,
    badSelection |-> FALSE, badHold |-> FALSE,
    badCancellation |-> FALSE, badResurrection |-> FALSE,
    badSchedule |-> FALSE, badExitReceipt |-> FALSE
  ]

Ready == s.boot = "Ready"
Supported == s.mode # "Unsupported"
HasIdentity == s.identity # None
ExitProven == s.exit \in {"None", "Cancelled", "Ended"}
LaunchProven == s.launch \in {"None", "Seeded", "NotStartedClosed", "Cleaned"}
LiveTarget == s.target \in s.runs
Blocked == s.control # "Open" \/ s.gate # "Open" \/ ~Ready
BarrierDebt == s.fencedOp # 0 \/ s.marker # 0
WorkEnabled == Ready /\ (s.fencedOp = 0 \/ s.wake = "Registered")
CurrentInput == [row |-> s.pg, control |-> s.controlRev, incarnation |-> s.crash]
EmptyInput == s.input \notin {"Queued", "Granted"}
Quiet == s.turn = "Idle" /\ ~s.schedule /\ ~s.blocker /\ ~s.hold /\ ~s.draft
ClosedOutput(n) == \A p \in Pieces: p <= n => s.out[p].status = "Confirmed"
FreshDrain == s.observedSource = s.source /\ s.pollKind = s.boundaryKind /\ s.captured >= s.required /\ ClosedOutput(s.required)
DrainEvidence == IF Fault = "CapturedIgnored" THEN ClosedOutput(s.captured) ELSE FreshDrain
AskEligible == Ready /\ Supported /\ ~Blocked /\ s.pg.run \in s.runs
               /\ Quiet /\ EmptyInput /\ DrainEvidence
PreCurrent == ~s.expired /\ ~s.cancelled /\ ~Blocked /\ LiveTarget
              /\ s.pg.rev = s.baseline
NewAllowed == ~s.cancelled /\ s.control = "Open" /\ s.external = None

Reserve ==
  /\ s.pc = "Idle" /\ s.op < 3 /\ AskEligible /\ s.pgAsk[s.pg.uuid] = 0
  /\ s' = [s EXCEPT !.pc = "Reserved", !.op = @ + 1, !.target = s.pg.run,
                    !.baseline = s.pg.rev,
                    !.pgAsk[s.pg.uuid] = IF Fault = "LatchAtReserve" THEN s.op + 1 ELSE @]
AskConsume ==
  /\ s.pc = "Reserved" /\ PreCurrent /\ AskEligible
  /\ s.pgAsk[s.target.uuid] = 0
  /\ s' = [s EXCEPT !.pc = "Consumed", !.pgAsk[s.target.uuid] = s.op,
                    !.spent[s.target.uuid] = s.op, !.eligibleSpend = @ \cup {s.target.uuid}]
AskOwnerCommit ==
  /\ s.pc = "Consumed" /\ PreCurrent /\ AskEligible /\ s.pgAsk[s.target.uuid] = s.op
  /\ s' = [s EXCEPT !.pc = "Committed", !.committed = @ \cup {s.op}, !.permit = TRUE]
AskSend ==
  /\ s.pc \in {"Committed", "Asked"} /\ s.permit /\ PreCurrent /\ AskEligible
  /\ s' = [s EXCEPT !.pc = "Asked", !.permit = FALSE,
                    !.asks[s.target.uuid] = @ + 1, !.turn = "Request"]
AskOwnerFailed ==
  /\ s.pc = "Consumed" /\ s.mode = "Ask"
  /\ s' = [s EXCEPT !.pc = "SpentUnsent"]
Stage ==
  /\ s.pc = "Asked" /\ PreCurrent /\ s.turn = "Request" /\ s.body = None /\ s.mode # "Latch"
  /\ s' = [s EXCEPT !.body = <<s.op, s.target, "Digest">>,
                    !.bodyReceipt = <<s.op, s.target, "Digest">>, !.pc = "Staged"]
Tick ==
  /\ s.pc \in Pre /\ ~s.expired /\ Ready
  /\ s' = [s EXCEPT !.expired = TRUE]
AbortPre ==
  /\ s.pc \in Pre /\ Ready
  /\ ~PreCurrent \/ ~EmptyInput \/ s.schedule \/ s.blocker \/ s.draft
  /\ s' = [s EXCEPT !.pc = IF s.cancelled THEN "Cancelled"
                           ELSE IF s.pgAsk[s.target.uuid] # 0 /\ s.asks[s.target.uuid] = 0
                                THEN "SpentUnsent" ELSE "Released",
                    !.permit = FALSE]

PrepareSeed ==
  /\ s.pc = "Staged" /\ ~s.prepared /\ PreCurrent
  /\ s' = [s EXCEPT !.prepared = TRUE]
ObserveBoundary ==
  /\ Ready /\ s.pc = "Staged" /\ s.reqEnded /\ s.boundaryKind = "Ordinary"
  /\ s' = [s EXCEPT !.boundaryKind = "Handoff", !.required = s.endOffset]
InstallBarrier ==
  /\ s.pc = "Staged" /\ s.bodyReceipt # None /\ s.prepared /\ PreCurrent /\ AskEligible
  /\ s.boundaryKind = "Handoff"
  /\ s' = [s EXCEPT !.pc = "Barrier", !.fencedOp = s.op,
                    !.identity = [old |-> s.target, new |-> Run("New", 1), effects |-> Effects(s.op)],
                    !.gate = "Installing", !.wake = "Registered", !.due = TRUE,
                    !.badSchedule = s.schedule,
                    !.badStaleDrain = ~FreshDrain]
ClaimRotationRow ==
  /\ WorkEnabled /\ s.pc = "Barrier" /\ s.marker = 0 /\ ~s.claimRecorded
  /\ NewAllowed /\ s.pg.rev = s.baseline /\ HasIdentity
  /\ s' = [s EXCEPT !.marker = s.op, !.markerOwner = "OwnerNode"]
RecordBarrierClaim ==
  /\ WorkEnabled /\ s.pc = "Barrier" /\ s.marker = s.op /\ s.markerOwner = "OwnerNode" /\ ~s.claimRecorded
  /\ s' = [s EXCEPT !.claimRecorded = TRUE, !.gate = "Active"]
StopArm ==
  /\ WorkEnabled /\ s.pc = "Barrier" /\ s.claimRecorded /\ NewAllowed
  /\ Quiet /\ LiveTarget /\ s.exit = "None" /\ HasIdentity /\ ~s.due
  /\ s' = [s EXCEPT !.exit = "Armed"]
ExitQueue ==
  /\ WorkEnabled /\ HasIdentity /\ s.exit = "Armed" /\ NewAllowed
  /\ s' = [s EXCEPT !.exit = "Queued"]
ExitCancel ==
  /\ WorkEnabled /\ HasIdentity
  /\ s.exit = "Queued" \/ (s.exit = "Armed" /\ ~NewAllowed)
  /\ s' = [s EXCEPT !.exit = "Cancelled"]
ExitIssue ==
  /\ WorkEnabled /\ HasIdentity
  /\ s.exit = "Queued" \/ (Fault = "NoTombstone" /\ s.exit = "Cancelled" /\ s.exitCount = 0)
  /\ LiveTarget /\ Quiet
  /\ s' = [s EXCEPT !.exit = IF Fault = "RawPartial" THEN "Partial" ELSE "Issuing",
                    !.exitCount = @ + 1, !.exitRecv = "InFlight",
                    !.badCancellation = @ \/ s.exit = "Cancelled",
                    !.badStray = @ \/ ~BarrierDebt]
ExitReplyLost ==
  /\ s.mode \in {"Exit", "Unavailable"}
  /\ s.exit \in {"Issuing", "Accepted"} /\ ~s.exitReplyLost
  /\ s' = [s EXCEPT !.exitReplyLost = TRUE]
ReceiverCrash ==
  /\ s.mode = "Unavailable" /\ s.exit = "Issuing"
  /\ s' = [s EXCEPT !.exit = "Ambiguous"]
ExitAccepted ==
  /\ s.exit = "Issuing" /\ s.exitRecv = "InFlight"
  /\ ~s.draft \/ Fault = "PtyAck"
  /\ s' = [s EXCEPT !.exit = "Accepted", !.exitRecv = "Applied", !.badExitReceipt = s.draft]
\* Receiver side: the supported adapter declines the in-flight effect ID atomically and keeps it closed.
ReceiverDecline ==
  /\ s.exitRecv = "InFlight" /\ s.exit = "Issuing" /\ s.draft
  /\ Fault \notin {"PtyAck", "IssuingFalseCancel"}
  /\ s' = [s EXCEPT !.exitRecv = "Closed"]
\* Owner side: Issuing becomes Cancelled only on the receiver's closure; it never creates that closure.
ProbeExit ==
  /\ WorkEnabled /\ s.exit = "Issuing"
  /\ s.exitRecv = "Closed" \/ (Fault = "ForgedTomb" /\ s.draft)
  /\ s' = [s EXCEPT !.exit = "Cancelled", !.exitTomb = TRUE]
DraftAsCancelled ==
  /\ Fault = "IssuingFalseCancel" /\ WorkEnabled /\ s.exit = "Issuing" /\ s.draft
  /\ s' = [s EXCEPT !.exit = "Cancelled"]
ExitLateApply ==
  /\ s.exit = "Cancelled" /\ s.exitRecv = "InFlight" /\ HasIdentity /\ s.identity.old \in s.runs
  /\ s' = [s EXCEPT !.runs = @ \ {s.identity.old}, !.badCancellation = TRUE, !.exitRecv = "Applied",
                    !.badCut = @ \/ s.turn # "Idle"]
ObserveEnded ==
  /\ WorkEnabled /\ HasIdentity /\ s.pc = "Barrier" /\ ~s.oldEnded
  /\ \/ s.exit = "Accepted" /\ s.turn = "Idle" /\ ~s.draft
     \/ ~LiveTarget
  /\ s' = [s EXCEPT !.runs = @ \ {s.identity.old}, !.oldEnded = TRUE, !.exit = "Ended",
                    !.badCut = @ \/ (LiveTarget /\ s.turn # "Idle")]

AppendOld ==
  /\ s.mode \in {"Output", "Combined"} /\ s.endOffset = 1 /\ s.finalOffset = None
  /\ s.oldEnded
  /\ s' = [s EXCEPT !.endOffset = 2]
FreezeOldFinal ==
  /\ WorkEnabled /\ s.oldEnded /\ s.finalOffset = None
  /\ s' = [s EXCEPT !.finalOffset = s.endOffset, !.required = s.endOffset,
                    !.boundaryKind = "Final",
                    !.tailWait = s.endOffset > s.captured]
CaptureSource ==
  /\ Ready /\ (s.captured # s.endOffset \/ s.pollKind # s.boundaryKind)
  /\ s.mode # "Unavailable" \/ ~s.oldEnded
  /\ s' = [s EXCEPT !.captured = s.endOffset, !.pollKind = s.boundaryKind]
DerivePiece(p) ==
  /\ Ready /\ p <= s.captured /\ ~s.out[p].derived /\ ~s.retired
  /\ s' = [s EXCEPT !.out[p].derived = TRUE]
OPrepare(p) ==
  /\ Ready /\ s.out[p].derived /\ s.out[p].status = "Empty" /\ ~s.retired
  /\ s' = [s EXCEPT !.out[p].status = "Prepared", !.out[p].prepared = @ \cup {s.out[p].key}]
OPostAccept(p) ==
  /\ s.out[p].status = "Prepared" /\ Ready
  /\ s' = [s EXCEPT !.out[p].status = "Accepted", !.out[p].tries = @ + 1,
                    !.out[p].remote[s.out[p].key] = @ + 1]
OPostReject(p) ==
  /\ s.out[p].status = "Prepared" /\ s.out[p].tries = 0 /\ Ready /\ s.mode = "Output"
  /\ s' = [s EXCEPT !.out[p].status = IF Fault = "LateRemote" THEN "Unknown" ELSE "Rejected",
                    !.out[p].deferred = Fault = "LateRemote", !.out[p].tries = 1]
OAck(p) ==
  /\ s.out[p].status = "Accepted" /\ Ready
  /\ s' = [s EXCEPT !.out[p].status = "Confirmed"]
OAckLost(p) ==
  /\ s.out[p].status = "Accepted" /\ p \notin s.ackLost
  /\ s.mode = "Output" \/ (s.mode = "Combined" /\ p = 2)
  /\ s' = [s EXCEPT !.out[p].status = "Unknown", !.ackLost = @ \cup {p}]
OConfirm(p) ==
  /\ s.out[p].status = "Unknown" /\ s.out[p].remote[s.out[p].key] > 0 /\ Ready
  /\ s.crash = 0 \/ s.replayAfterBoot
  /\ s' = [s EXCEPT !.out[p].status = "Confirmed"]
ORetrySamePiece(p) ==
  /\ Ready /\ s.out[p].tries = 1
  /\ \/ s.out[p].status = "Rejected"
     \/ s.out[p].status = "Unknown" /\ Fault = "RetryUnknown"
     \/ s.out[p].status = "Unknown" /\ Fault = "LateRemote"
        /\ s.out[p].deferred /\ s.out[p].remote[1] = 0
  /\ s' = [s EXCEPT !.out[p].status = "Prepared", !.out[p].prepared = @ \cup {s.out[p].key}]
LateRemoteCommit(p) ==
  /\ s.out[p].deferred /\ s.out[p].tries = 2
  /\ s' = [s EXCEPT !.out[p].deferred = FALSE, !.out[p].remote[1] = @ + 1]
OBootReplay ==
  /\ s.crash = 1 /\ Ready /\ ~s.replayAfterBoot
  /\ \E p \in s.ackLost: s.out[p].status = "Unknown"
  /\ s' = [s EXCEPT !.replayAfterBoot = TRUE]
DeriveAgainOnBind ==
  /\ Ready /\ s.launch \in {"Attached", "Seeded"} /\ s.oldEnded /\ ~s.replayed
  /\ s.out[1].status = "Confirmed"
  /\ s' = [s EXCEPT !.replayed = TRUE,
                    !.out[1] = IF Fault = "Rekey" THEN [@ EXCEPT !.key = 2, !.status = "Empty", !.tries = 0] ELSE @]
FinalCovered == s.finalOffset # None /\ s.boundaryKind = "Final" /\ FreshDrain
DrainFinal == s.finalOffset # None /\ DrainEvidence
RetireOldSource ==
  /\ WorkEnabled /\ s.pc \in Terminal /\ s.oldEnded /\ ~s.retired /\ FinalCovered
  /\ s' = [s EXCEPT !.retired = TRUE]

LaunchArm ==
  /\ WorkEnabled /\ s.pc = "Barrier" /\ s.oldEnded /\ DrainFinal
  /\ HasIdentity /\ NewAllowed /\ s.launch = "None"
  /\ s' = [s EXCEPT !.launch = "Armed", !.badFinal = ~FinalCovered,
                    !.badStaleDrain = @ \/ ~FreshDrain]
LaunchWithInitialSeed ==
  /\ WorkEnabled /\ HasIdentity /\ s.launch = "Armed" /\ NewAllowed
  /\ s' = [s EXCEPT !.launch = "Unplaced", !.launchCount = @ + 1,
                    !.runs = @ \cup {s.identity.new},
                    !.composerSeed = Fault = "ComposerSeed",
                    !.badResurrection = @ \/ s.cancelled]
LaunchNotStartedClosed ==
  /\ WorkEnabled /\ s.mode = "Startup" /\ HasIdentity /\ s.launch = "Armed" /\ NewAllowed
  /\ s' = [s EXCEPT !.launch = "NotStartedClosed", !.launchCount = @ + 1]
LaunchReplyLost ==
  /\ s.mode = "Startup"
  /\ s.launch = "Unplaced" /\ ~s.launchReplyLost
  /\ s' = [s EXCEPT !.launchReplyLost = TRUE]
RecoverUnplaced ==
  /\ WorkEnabled /\ HasIdentity /\ s.launch = "Unplaced" /\ s.identity.new \in s.runs
  /\ s' = [s EXCEPT !.launch = "Located"]
ProbeExecutionEvidence ==
  /\ WorkEnabled /\ s.launch = "Located"
  /\ s' = [s EXCEPT !.launch = "Proven"]
ObserveOwnStart ==
  /\ WorkEnabled /\ HasIdentity /\ s.launch = "Proven" /\ s.identity.new \in s.runs
  /\ s' = [s EXCEPT !.launch = "OwnStart", !.ownStart = s.identity.new]
Attach ==
  /\ WorkEnabled /\ HasIdentity /\ s.launch = "OwnStart" /\ s.identity.new \in s.runs
  /\ s' = [s EXCEPT !.launch = "Attached"]
SeedReceipt ==
  /\ WorkEnabled /\ HasIdentity /\ s.launch = "Attached" /\ ~s.composerSeed
  /\ s' = [s EXCEPT !.launch = "Seeded", !.seedCount = @ + 1,
                    !.cleanupWitness = s.cancelled]
SeedRejectedClosed ==
  /\ WorkEnabled /\ HasIdentity /\ s.launch = "Attached" /\ ~s.composerSeed
  /\ s.mode = "Startup"
  /\ s' = [s EXCEPT !.launch = "RejectedClosed"]
CleanupUnseeded ==
  /\ WorkEnabled /\ HasIdentity /\ s.launch = "RejectedClosed"
  /\ s' = [s EXCEPT !.launch = "Cleaned", !.runs = @ \ {s.identity.new}]

OwnPublished == HasIdentity /\ s.pg.event = s.identity.effects.publish /\ s.pg.run = s.identity.new
ReceiptCurrent == s.receipt # None /\ s.receipt = s.pg /\ OwnPublished
NewSelection(g, event, run) == [uuid |-> g, rev |-> s.pg.rev + 1, event |-> event, run |-> run]
BeginPublish ==
  /\ WorkEnabled /\ HasIdentity /\ s.pc = "Barrier" /\ s.control = "Open" /\ ~s.cancelled
  /\ s.launch \in {"Attached", "Seeded"} /\ s.publish = "None"
  /\ s' = [s EXCEPT !.publish = "Armed"]
SelfPublish ==
  /\ WorkEnabled /\ HasIdentity /\ s.publish = "Armed"
  /\ s' = IF s.pg.rev = s.baseline
          THEN [s EXCEPT !.pg = NewSelection("New", s.identity.effects.publish, s.identity.new),
                         !.publish = "Committed"]
          ELSE [s EXCEPT !.publish = "False"]
PublishReplyLost ==
  /\ s.mode \in {"Recovery", "UnavailablePG"}
  /\ s.publish = "Committed" /\ s.falseRead = "None"
  /\ s' = [s EXCEPT !.publish = "Lost"]
RetryPublish ==
  /\ WorkEnabled /\ (s.publish = "Lost" \/ (s.publish = "Committed" /\ ~OwnPublished))
  /\ s' = [s EXCEPT !.publish = "False", !.falseRead = "None"]
ReadAfterCASFalse ==
  /\ WorkEnabled /\ s.publish = "False" /\ s.falseRead = "None"
  /\ s' = CASE s.mode = "UnavailablePG" ->
                  [s EXCEPT !.falseRead = "Unknown"]
           [] OwnPublished ->
                  [s EXCEPT !.falseRead = "Self", !.publish = "Committed",
                            !.lostPublishWitness = s.crash = 1]
           [] s.pg.event = <<"Clear", 0>> ->
                  [s EXCEPT !.falseRead = "Clear", !.publish = "Superseded", !.cancelled = TRUE]
           [] OTHER ->
                  [s EXCEPT !.falseRead = "External", !.publish = "Superseded", !.cancelled = TRUE]
PublishReceiptRecord ==
  /\ WorkEnabled /\ s.pc = "Barrier" /\ s.publish = "Committed" /\ OwnPublished
  /\ s' = [s EXCEPT !.publish = "Recorded", !.receipt = s.pg,
                    !.cache = IF NewAllowed THEN s.pg ELSE @]
RollbackSelector ==
  /\ Fault # "NoRollback" /\ WorkEnabled /\ HasIdentity /\ s.pc = "Barrier"
  /\ s.launch = "Cleaned" /\ s.publish = "Recorded" /\ OwnPublished
  /\ LET sel == NewSelection("Old", <<"Rollback", s.op>>, s.identity.old)
     IN s' = [s EXCEPT !.pg = sel, !.cache = sel, !.publish = "RolledBack",
                       !.rollbackWitness = TRUE]
FalseAsDone ==
  /\ Fault = "FalseAsDone" /\ WorkEnabled /\ s.publish = "False"
  /\ s' = [s EXCEPT !.pc = "Done"]
LegacyFinalCAS ==
  /\ Fault = "SameUuidAba" /\ WorkEnabled /\ HasIdentity /\ s.pc = "Barrier"
  /\ s.launch = "Seeded" /\ s.receipt # None
  /\ s.external # None /\ s.external.uuid = "Old" /\ s.pg = s.external
  /\ s' = [s EXCEPT !.pg = NewSelection("New", s.identity.effects.publish, s.identity.new),
                    !.badSelection = TRUE]
ExternalChoose(g) ==
  /\ Ready /\ s.control = "Open"
  /\ IF s.mode = "Latch"
     THEN /\ s.pc \in Terminal /\ s.turn = "Idle" /\ s.selections < 2
          /\ g = IF s.selections = 0 THEN "Other" ELSE "Old"
     ELSE /\ s.mode = "Selector"
          /\ s.pc = "Barrier" /\ s.launch \in {"Attached", "Seeded"} /\ s.selections = 0
  /\ LET run == IF g = "Old" /\ s.mode = "Latch" THEN Run("Old", 2)
                ELSE Run(g, 1)
         sel == NewSelection(g, <<"External", 0>>, run)
     IN s' = [s EXCEPT !.external = sel, !.pg = sel, !.cache = sel, !.selections = @ + 1,
                      !.pc = IF s.mode = "Latch" THEN "Idle" ELSE @,
                      !.expired = IF s.mode = "Latch" THEN FALSE ELSE @,
                      !.runs = IF s.mode = "Latch" THEN {run} ELSE @,
                      !.oldChoiceWitness = s.publish = "Recorded" /\ g = "Old"]
Supersede ==
  /\ WorkEnabled /\ s.pc = "Barrier" /\ s.external # None /\ ~s.cancelled
  /\ s' = [s EXCEPT !.cancelled = TRUE]
NativeFinalizer ==
  /\ WorkEnabled /\ HasIdentity /\ s.nativeUsed /\ ~s.lateFinalize /\ s.receipt # None
  /\ s' = [s EXCEPT !.lateFinalize = TRUE]

CanAbort == ~NewAllowed \/ s.exit = "Cancelled" \/ s.launch \in {"NotStartedClosed", "Cleaned"}
EffectsSettled == ExitProven /\ LaunchProven /\ (~s.oldEnded \/ FinalCovered)
Release ==
  /\ WorkEnabled /\ HasIdentity /\ s.pc = "Barrier" /\ EffectsSettled
  /\ \/ s.launch = "Seeded" /\ ReceiptCurrent /\ NewAllowed
     \/ CanAbort /\ s.publish \notin {"Armed", "Committed", "Lost", "False"}
        /\ (~OwnPublished \/ Fault = "NoRollback")
  /\ s' = [s EXCEPT !.pc = IF NewAllowed /\ ReceiptCurrent /\ s.launch = "Seeded" THEN "Done"
                           ELSE IF s.cancelled THEN "Cancelled" ELSE "Released"]
ReleaseRotationRow ==
  /\ Ready /\ s.pc \in Terminal /\ s.marker = s.op /\ s.marker # 0 /\ s.markerOwner = "OwnerNode"
  /\ s.control \in {"Open", "Teardown"} /\ HasIdentity
  /\ s' = [s EXCEPT !.marker = 0, !.markerOwner = None]
Unfence ==
  /\ Ready /\ s.pc \in Terminal /\ s.marker = 0 /\ s.fencedOp # 0 /\ ~s.due
  /\ s.control \in {"Open", "Teardown"}
  /\ s' = [s EXCEPT !.fencedOp = 0, !.gate = "Open", !.wake = "None", !.due = FALSE]

DeclareNotice ==
  /\ WorkEnabled /\ s.pc \in {"Released", "Cancelled"} /\ HasIdentity /\ s.notice = "None"
  /\ s' = [s EXCEPT !.notice = "Intent"]
NoticeEnqueue ==
  /\ Ready /\ s.notice = "Intent"
  /\ s' = [s EXCEPT !.notice = "Enqueued", !.noticePosts = IF @ = 0 THEN 1 ELSE @]
NoticeRecord ==
  /\ Ready /\ s.notice = "Enqueued"
  /\ s' = [s EXCEPT !.notice = "Recorded"]

ClearBegin ==
  /\ Ready /\ s.control = "Open" /\ s.controlRev = 0
  /\ CASE s.mode = "Ask" -> s.pc \in {"Consumed", "Committed"}
       [] s.mode = "Control" -> s.exit = "Queued" \/ s.launch = "Attached"
       [] s.mode = "Recovery" -> s.launch = "Attached" /\ s.crash = 1
       [] s.mode = "Combined" -> s.launch = "Attached" /\ s.direct = "KeRejectedBeforeSeed"
                                   /\ s.remoteBlocked /\ s.replayAfterBoot /\ s.publish = "Armed"
       [] OTHER -> FALSE
  /\ s' = [s EXCEPT !.control = "Clearing"]
OwnerClearCommit ==
  /\ Ready /\ s.control = "Clearing"
  /\ s' = [s EXCEPT !.control = "Cleanup", !.controlRev = @ + 1, !.cancelled = TRUE,
                    !.permit = FALSE,
                    !.clearTarget = ~EmptyInput,
                    !.input = IF EmptyInput THEN @ ELSE "Cancelled"]
ClearSelectorRow ==
  /\ Ready /\ s.control = "Cleanup" /\ ~s.clearRow
  /\ s' = [s EXCEPT !.clearRow = TRUE, !.pg = NewSelection(None, <<"Clear", 0>>, None)]
EffectCleanup ==
  /\ WorkEnabled /\ s.cancelled /\ s.launch = "Armed"
  /\ s' = [s EXCEPT !.launch = "None"]
ClearTeardownDone ==
  /\ Ready /\ s.control = "Cleanup" /\ s.clearRow /\ s.pc \notin (Pre \cup {"Barrier"}) /\ EffectsSettled
  /\ s' = [s EXCEPT !.control = "Teardown", !.runs = {}, !.turn = "Idle", !.cache = s.pg]
OpenControl ==
  /\ Ready /\ s.control = "Teardown" /\ ~BarrierDebt
  /\ s' = [s EXCEPT !.control = "Open"]
UserStop ==
  /\ Ready /\ s.mode = "Control" /\ s.pc = "Barrier" /\ s.exit = "Queued" /\ ~s.cancelled
  /\ s' = [s EXCEPT !.cancelled = TRUE, !.controlRev = @ + 1, !.permit = FALSE]
ExternalTerminate ==
  /\ Ready /\ s.mode = "Control" /\ s.pc = "Barrier" /\ s.exit = "Accepted" /\ LiveTarget /\ ~s.cancelled
  /\ s' = [s EXCEPT !.runs = @ \ {s.target}, !.turn = "Idle", !.cancelled = TRUE, !.controlRev = @ + 1]
RestartReset ==
  /\ Ready /\ s.mode = "Control" /\ s.pc = "Barrier" /\ s.exit = "Queued" /\ s.restart = "None" /\ ~s.cancelled
  /\ s' = [s EXCEPT !.restart = "Reset", !.cancelled = TRUE, !.controlRev = @ + 1]
RestartSeed ==
  /\ Ready /\ ~Blocked /\ ~BarrierDebt /\ s.restart = "Reset"
  /\ s' = [s EXCEPT !.restart = "ExistingSeed"]
CancelQueued ==
  /\ Ready /\ s.mode = "Control" /\ ~EmptyInput
  /\ s' = [s EXCEPT !.input = "Cancelled"]

Arrive ==
  /\ s.input = "Absent"
  /\ CASE s.mode = "Core" -> s.pc \in {"Staged", "Barrier"}
       [] s.mode \in {"Control", "Combined", "Unavailable"} -> s.exit = "Queued"
       [] s.mode = "Hold" -> TRUE
       [] OTHER -> FALSE
  /\ s' = [s EXCEPT !.input = "Queued", !.admitted = TRUE]
PinGrant ==
  /\ ~Blocked /\ s.restart # "Reset" /\ ~s.hold /\ s.turn = "Idle" /\ s.input = "Queued"
  /\ s.pg.run \in s.runs
  /\ s' = [s EXCEPT !.input = "Granted", !.grant = CurrentInput]
RevokeGrant ==
  /\ s.input = "Granted" /\ (Blocked \/ s.grant # CurrentInput \/ s.pg.run \notin s.runs)
  /\ s' = [s EXCEPT !.input = "Queued", !.grant = None]
FireGrant ==
  /\ ~Blocked /\ ~s.hold /\ s.turn = "Idle" /\ s.input = "Granted"
  /\ s.grant = CurrentInput /\ s.pg.run \in s.runs
  /\ s' = [s EXCEPT !.input = "Delivered", !.turn = "Ordinary", !.deliveryCount = @ + 1,
                    !.deliveries = @ \cup {s.pg.run}, !.badBarrier = BarrierDebt,
                    !.badSeedFirst = HasIdentity /\ (s.pg.run = s.identity.new) /\ s.seedCount = 0,
                    !.firedWith = s.grant, !.firedAt = CurrentInput, !.badHold = s.hold]
Retain ==
  /\ ~Blocked /\ s.input = "Queued" /\ (s.pg.run \notin s.runs \/ s.hold)
  /\ s' = [s EXCEPT !.input = "Retained"]
DirectInput(origin) ==
  /\ s.mode \in {"Control", "Recovery", "Combined", "Unavailable"}
  /\ HasIdentity \/ (Fault = "BarrierVolatile" /\ s.fencedOp # 0)
  /\ s.direct = "None" /\ s.turn = "Idle" /\ s.runs # {}
  /\ origin = "KE" \/ s.mode = "Control"
  /\ s.launch = "Unplaced" \/ (Fault = "BarrierVolatile" /\ Ready /\ s.crash = 1)
  /\ IF Fault = "KeBypass" /\ origin = "KE" /\ s.launch \in {"Unplaced", "Located", "Proven", "OwnStart", "Attached"}
     THEN s' = [s EXCEPT !.direct = "Sent", !.badSeedFirst = TRUE, !.badBarrier = BarrierDebt]
     ELSE IF Blocked \/ s.hold
          THEN s' = [s EXCEPT !.direct = IF origin = "KE" /\ s.launch \in {"Unplaced", "Located", "Proven",
                                                                           "OwnStart", "Attached"}
                                      THEN "KeRejectedBeforeSeed" ELSE "Rejected"]
          ELSE s' = [s EXCEPT !.direct = "Sent", !.turn = "Direct",
                             !.badBarrier = BarrierDebt, !.badHold = s.hold]
RemoteInput ==
  /\ s.mode = "Combined" /\ s.boot = "Down" /\ s.marker # 0 /\ ~s.remoteBlocked
  /\ s' = [s EXCEPT !.remoteBlocked = TRUE]
NativeInput ==
  /\ s.mode \in {"Exit", "Selector"} /\ ~s.nativeUsed /\ LiveTarget
  /\ s.mode # "Selector" \/ s.exit = "Accepted"
  /\ s.turn = "Idle" /\ s.pc = "Barrier" /\ s.exit \in {"Issuing", "Accepted"}
  /\ s' = [s EXCEPT !.turn = "Native", !.nativeUsed = TRUE,
                    !.draft = s.exit = "Issuing"]
FireSchedule ==
  /\ s.schedule /\ s.turn = "Idle" /\ s.pc = "Idle"
  /\ s' = [s EXCEPT !.schedule = FALSE, !.turn = "Native"]
AddBlocker ==
  /\ s.mode = "Core" /\ s.pc = "Staged" /\ ~s.addedBlocker
  /\ s' = [s EXCEPT !.blocker = TRUE, !.addedBlocker = TRUE]
RemoveBlocker ==
  /\ s.blocker
  /\ s' = [s EXCEPT !.blocker = FALSE]
EndTurn ==
  /\ s.turn # "Idle"
  /\ s' = [s EXCEPT !.turn = "Idle",
                    !.reqEnded = @ \/ (s.turn = "Request" /\ s.body # None),
                    !.draft = IF s.exit = "Issuing" THEN @ ELSE FALSE]
DismissDraft ==
  /\ s.draft /\ s.exit = "Cancelled" /\ s.turn = "Idle"
  /\ s' = [s EXCEPT !.draft = FALSE]

\* Only the local process state is lost. External effects and both stores survive.
Crash ==
  /\ Ready /\ s.crash = 0
  /\ CASE s.mode = "Ask" -> s.pc \in {"Consumed", "Committed", "Asked"}
       [] s.mode = "Output" -> \E p \in s.ackLost: s.out[p].status = "Unknown"
       [] s.mode = "Core" -> s.gate = "Installing"
       [] s.mode \in {"Recovery", "Unavailable"} -> s.fencedOp # 0
       [] s.mode = "Combined" -> s.oldEnded /\ s.finalOffset = 2 /\ s.out[2].status = "Unknown"
       [] OTHER -> FALSE
  /\ s' = [s EXCEPT !.boot = "Down", !.crash = 1, !.permit = FALSE,
                    !.gate = "Loading", !.wake = "None",
                    !.control = IF @ = "Clearing" THEN "Open" ELSE @]
BootLoad ==
  /\ s.boot = "Down"
  /\ s' = [s EXCEPT !.boot = "Loaded",
                    !.identity = IF Fault = "BarrierVolatile" THEN None ELSE @,
                    !.publish = IF @ = "Committed" /\ s.falseRead = "None" THEN "Lost" ELSE @,
                    !.pc = IF s.pc \in {"Consumed", "Committed"} /\ Fault # "RecreatePermit"
                           THEN "SpentUnsent" ELSE @,
                    !.zeroOwnerWitness = s.pc = "Committed" /\ s.asks[s.target.uuid] = 0]
RestoreGates ==
  /\ s.boot = "Loaded"
  /\ s' = [s EXCEPT !.boot = "Gates",
                    !.gate = IF ~HasIdentity \/ s.fencedOp = 0 THEN "Open"
                             ELSE IF s.claimRecorded THEN "Active" ELSE "Installing"]
RearmRotationWake ==
  /\ s.boot = "Gates" /\ HasIdentity /\ s.fencedOp # 0 /\ s.wake = "None"
  /\ Fault # "WakeMissing"
  /\ s' = [s EXCEPT !.wake = "Registered", !.due = TRUE]
BootReady ==
  /\ s.boot = "Gates"
  /\ s.fencedOp = 0 \/ s.wake = "Registered" \/ Fault \in {"BarrierVolatile", "WakeMissing"}
  /\ s' = [s EXCEPT !.boot = "Ready",
                    !.permit = Fault = "RecreatePermit" /\ s.pc \in {"Committed", "Asked"}]
RunRotationDue ==
  /\ Ready /\ s.wake = "Registered" /\ s.due
  /\ s' = [s EXCEPT !.due = FALSE,
                    !.ranEmptyDue = @ \/ EmptyInput,
                    !.restoreWitness = @ \/ (s.crash = 1 /\ EmptyInput /\ s.exit \in {"Armed", "Queued",
                                                                                      "Issuing", "Accepted"})]

System ==
  \/ AskConsume \/ AskOwnerCommit \/ AskSend \/ AskOwnerFailed \/ Tick \/ AbortPre
  \/ PrepareSeed \/ ObserveBoundary \/ InstallBarrier \/ ClaimRotationRow \/ RecordBarrierClaim
  \/ StopArm \/ ExitQueue \/ ExitCancel \/ ExitIssue \/ ExitAccepted \/ ReceiverDecline \/ ProbeExit \/ DraftAsCancelled \/ ObserveEnded
  \/ FreezeOldFinal \/ CaptureSource \/ RetireOldSource
  \/ \E p \in Pieces: DerivePiece(p) \/ OPrepare(p) \/ OPostAccept(p) \/ OPostReject(p) \/ OAck(p)
                       \/ OConfirm(p) \/ ORetrySamePiece(p) \/ LateRemoteCommit(p)
  \/ OBootReplay \/ DeriveAgainOnBind
  \/ LaunchArm \/ LaunchWithInitialSeed \/ LaunchNotStartedClosed \/ RecoverUnplaced \/ ProbeExecutionEvidence \/ ObserveOwnStart
  \/ Attach \/ SeedReceipt \/ SeedRejectedClosed \/ CleanupUnseeded
  \/ BeginPublish \/ SelfPublish \/ RollbackSelector \/ RetryPublish \/ ReadAfterCASFalse \/ PublishReceiptRecord \/ FalseAsDone
  \/ LegacyFinalCAS \/ Supersede \/ NativeFinalizer \/ Release \/ ReleaseRotationRow \/ Unfence
  \/ DeclareNotice \/ NoticeEnqueue \/ NoticeRecord
  \/ OwnerClearCommit \/ ClearSelectorRow \/ EffectCleanup \/ ClearTeardownDone \/ OpenControl \/ RestartSeed
  \/ PinGrant \/ RevokeGrant \/ FireGrant \/ Retain \/ EndTurn \/ DismissDraft
  \/ BootLoad \/ RestoreGates \/ RearmRotationWake \/ BootReady \/ RunRotationDue

Environment ==
  \/ Reserve \/ Stage \/ Arrive \/ (\E origin \in DirectOrigins: DirectInput(origin))
  \/ NativeInput \/ FireSchedule \/ AddBlocker \/ RemoveBlocker \/ RemoteInput \/ AppendOld \/ Crash \/ ExitReplyLost \/ ExitLateApply \/ ReceiverCrash \/ LaunchReplyLost
  \/ (\E p \in Pieces: OAckLost(p)) \/ PublishReplyLost \/ (\E g \in UUIDs: ExternalChoose(g))
  \/ ClearBegin \/ CancelQueued \/ UserStop \/ ExternalTerminate \/ RestartReset

Next == System \/ Environment
\* Fairness applies to enabled state-changing passes. Unavailable observations can stay pending.
Spec == Init /\ [][Next]_vars /\ WF_vars(System)

TypeOK ==
  /\ s.mode \in Modes /\ s.pc \in Pc /\ s.op \in 0..3
  /\ s.runs \subseteq Runs /\ s.target \in Runs \cup {None}
  /\ s.pgAsk \in [UUIDs -> 0..3] /\ s.spent \in [UUIDs -> 0..3]
  /\ s.eligibleSpend \subseteq UUIDs /\ s.committed \subseteq Ops /\ s.asks \in [UUIDs -> 0..2]
  /\ s.fencedOp \in 0..3 /\ s.marker \in 0..3
  /\ IF HasIdentity THEN s.identity.old \in Runs /\ s.identity.new \in Runs
                         /\ s.identity.effects = Effects(s.op)
     ELSE TRUE
  /\ s.exit \in ExitStates /\ s.launch \in LaunchStates
  /\ s.exitRecv \in {"None", "InFlight", "Applied", "Closed"}
  /\ s.boot \in {"Down", "Loaded", "Gates", "Ready"}
  /\ s.gate \in {"Open", "Installing", "Active", "Loading"}
  /\ s.control \in {"Open", "Clearing", "Cleanup", "Teardown"}
  /\ s.turn \in {"Idle", "Request", "Native", "Ordinary", "Direct"}
  /\ s.publish \in {"None", "Armed", "Committed", "Lost", "False", "Recorded", "Superseded", "RolledBack"}
  /\ s.falseRead \in {"None", "Unknown", "Self", "Clear", "External"}
  /\ s.wake \in {"None", "Registered"} /\ s.due \in BOOLEAN
  /\ s.exitCount \in 0..2 /\ s.launchCount \in 0..1 /\ s.seedCount \in 0..1
  /\ s.pg.uuid \in UUIDs \cup {None} /\ s.pg.run \in Runs \cup {None} /\ s.pg.rev \in 0..4
  /\ s.crash \in 0..1 /\ s.controlRev \in 0..2 /\ s.captured \in 0..2
  /\ s.endOffset \in 0..2 /\ s.required \in 0..2 /\ s.finalOffset \in (0..2) \cup {None}
  /\ s.boundaryKind \in PollStages /\ s.pollKind \in PollStages \cup {None}
  /\ \A p \in Pieces:
       /\ s.out[p].key \in Keys /\ s.out[p].status \in PostStates
       /\ s.out[p].prepared \subseteq Keys /\ s.out[p].tries \in 0..2 /\ s.out[p].remote \in [Keys -> 0..2]
NoTurnCut == ~s.badCut
SingleExecution == HasIdentity => ~(s.identity.old \in s.runs /\ s.identity.new \in s.runs)
ExactEffectIdentity ==
  /\ BarrierDebt => HasIdentity /\ s.identity.old = s.target /\ s.identity.new = Run("New", 1)
                       /\ s.identity.effects = Effects(s.fencedOp)
  /\ s.marker # 0 => s.marker = s.fencedOp /\ s.markerOwner = "OwnerNode"
NoStrayEffect == ~s.badStray
ExitCancellationFinal == ~s.badCancellation
ExitClosureEvidenced == s.exitTomb => s.exitRecv = "Closed"
ExitEffectAtMostOnce == s.exitCount <= 1
ExitReceiptRequiresCommand == ~s.badExitReceipt
UnsupportedHasNoEffects ==
  ~Supported => s.op = 0 /\ (\A g \in UUIDs: s.pgAsk[g] = 0) /\ ~BarrierDebt
                /\ s.exitCount = 0 /\ s.launchCount = 0
LatchOnlyForEligibleRequest == \A g \in UUIDs: s.pgAsk[g] # 0 => g \in s.eligibleSpend
LatchOnlyIfAsked == LatchOnlyForEligibleRequest
LatchDurable == \A g \in UUIDs: s.spent[g] # 0 => s.pgAsk[g] = s.spent[g]
NoRepeatedRequest == \A g \in UUIDs: s.asks[g] <= 1
AskRequiresCommittedOwner ==
  \A g \in UUIDs: s.asks[g] > 0 => s.pgAsk[g] # 0 /\ s.pgAsk[g] \in s.committed
InputExactlyOneSession == s.deliveryCount <= 1 /\ Cardinality(s.deliveries) = s.deliveryCount
ManagedCustodyPreserved == s.admitted => s.input \in {"Queued", "Granted", "Delivered", "Cancelled", "Retained"}
BodyReceiptDurable == s.body = s.bodyReceipt
SeedFirst == ~s.badSeedFirst
SeedAttemptOnce == s.seedCount <= 1 /\ s.launchCount <= 1
NoComposerSeed == ~s.composerSeed
NoHoldBypass == ~s.badHold
ReadyRequiresOwnStart == s.seedCount > 0 => HasIdentity /\ s.ownStart = s.identity.new
                                           /\ s.launch = "Seeded"
RespectExternalSelection == ~s.badSelection /\ (s.external # None /\ s.pg.event # <<"Clear", 0>> => s.pg = s.external)
NoSelfCancel == s.falseRead = "Self" /\ s.external = None /\ s.controlRev = 0 => ~s.cancelled
NoFalseCasCompletion == s.pc = "Done" => s.publish = "Recorded" /\ s.receipt # None
NoStaleGrant == s.firedWith = s.firedAt
BarrierBeforeGrant == ~s.badBarrier
ClearedNotDelivered == s.clearTarget => s.input = "Cancelled" /\ s.deliveryCount = 0
NoResurrectionAfterControl == ~s.badResurrection
NoDuplicateNotice == s.noticePosts <= 1
NoDuplicatePost == NoDuplicateNotice /\ \A p \in Pieces: s.out[p].remote[1] + s.out[p].remote[2] <= 1
OutputIdentityStable == \A p \in Pieces: s.out[p].key = 1
NoOutputWithoutPrepared == \A p \in Pieces, k \in Keys:
  s.out[p].remote[k] > 0 => k \in s.out[p].prepared
OObligationPreserved == s.retired => s.finalOffset # None /\ ClosedOutput(s.finalOffset)
FinalCaptureCovered == ~s.badFinal /\ (s.retired => s.captured >= s.finalOffset)
NoStaleDrain == ~s.badStaleDrain
RotationWakeRestored == Ready /\ BarrierDebt => s.wake = "Registered"
NoScheduleLoss == ~s.badSchedule /\ (s.schedule => s.op = 0)
NoUnseededSelection ==
  HasIdentity /\ s.pc \in Terminal /\ s.seedCount = 0 =>
    s.pg.event # s.identity.effects.publish /\ s.cache.event # s.identity.effects.publish
CleanupOnlyAfterClear == s.control = "Teardown" => s.runs = {} /\ s.clearRow

ReservationResolved == (s.pc \in (Pre \cup {"Barrier"})) ~> (s.pc \in Terminal)
BarrierReleases == BarrierDebt ~> ~BarrierDebt
QueuedLeaves == (~EmptyInput) ~> (s.input \in {"Delivered", "Cancelled", "Retained"})
RotationDueRuns == (s.wake = "Registered" /\ s.due) ~> ~s.due
OutputDebtSettles == (s.finalOffset # None) ~> FinalCovered

W_PgOnly == ~(s.pc = "SpentUnsent" /\ Ready /\ s.crash = 1 /\ s.pgAsk["Old"] # 0
              /\ s.committed = {} /\ s.asks["Old"] = 0)
W_OwnerOnly == ~(s.pc = "SpentUnsent" /\ Ready /\ s.zeroOwnerWitness /\ s.asks["Old"] = 0 /\ ~s.permit)
W_OutputReplay == ~(s.replayAfterBoot /\ s.out[1].status = "Confirmed" /\ NoDuplicatePost)
W_OutputRebound == ~(s.replayed /\ s.out[1].status = "Confirmed" /\ NoDuplicatePost)
W_FinalTail == ~(s.tailWait /\ s.finalOffset = 2 /\ ~FinalCovered /\ s.launch = "None")
W_OldReselected == ~(s.oldChoiceWitness /\ s.launch = "Seeded" /\ s.pc = "Cancelled" /\ s.pg.uuid = "Old")
W_OwnCasRecovered == ~(s.lostPublishWitness /\ s.publish = "Recorded" /\ s.pc = "Done")
W_EmptyWake == ~s.restoreWitness
W_KeRejected == ~(s.direct = "KeRejectedBeforeSeed")
W_ClearCleanup == ~(s.cleanupWitness /\ s.control = "Teardown" /\ s.pc = "Cancelled")
W_LatchABA == ~(s.mode = "Latch" /\ s.selections = 2 /\ s.asks["Old"] = 1 /\ s.asks["Other"] = 1
                /\ s.pg.run = Run("Old", 2))
W_Combined == ~(s.mode = "Combined" /\ s.remoteBlocked /\ s.replayAfterBoot
                /\ s.direct = "KeRejectedBeforeSeed" /\ s.control = "Teardown" /\ s.pc = "Cancelled")
W_UnavailableCAS == ~(s.mode = "UnavailablePG" /\ s.publish = "False" /\ s.falseRead = "Unknown"
                       /\ BarrierDebt /\ s.pc = "Barrier")
W_UnavailableExit == ~(s.exit = "Ambiguous" /\ s.target \in s.runs /\ BarrierDebt)
W_SeedRollback == ~(s.rollbackWitness /\ s.pc = "Released" /\ s.pg.uuid = "Old" /\ ~BarrierDebt)
W_ExitDeclined == ~(s.exitTomb /\ s.pc = "Released" /\ s.identity.old \in s.runs /\ ~BarrierDebt)
W_MarkerCleared == ~(s.pc = "Done" /\ s.claimRecorded /\ ~BarrierDebt /\ s.crash = 1)
=============================================================================
