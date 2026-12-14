-------------------- MODULE NativeCompletionRecord --------------------
\* Completion records of a native-owned turn: transcript, channel session selector, scheduled
\* outcome, work, first input reactions and cleanup order.
EXTENDS Naturals
CONSTANTS Mode, Scenario

VARIABLES outcome, row, cleared, stage, ended, recorded, rows, scope, sched, schedWrites,
          afterClear, deleted, acked, booted, crashed, nativeWork, watcherWork, registry,
          selector, inputView, residueListed
VARIABLE view
base == <<outcome, row, cleared, stage, ended, recorded, rows, scope, sched, schedWrites,
          afterClear, deleted, acked, booted, crashed, nativeWork, watcherWork, registry,
          selector, inputView, residueListed>>
vars == <<base, view>>

Primary == Scenario # "Follower"
EmptyBody == Scenario = "Empty"
Readable == Scenario # "Unreadable"
WriteOk == Scenario # "WriteFail"
ClearScenario == Scenario = "ClearBeforeRecord"
\* Work dispatch A belongs to the turn; its row lacks the id when the intake lookup failed.
DispatchTurn == Scenario \in {"Normal", "WatcherRace", "CrashAfterRecord", "NoDispatchId",
                              "PromptOnlyId", "FirstMissLateHit", "RegistryContended"}
\* Intake asks twice: before the prompt and before the row. A first hit pins the row to it;
\* a first miss leaves the row to the later lookup, as the base did.
\* PromptOnlyId: the first lookup finds A and the later one fails.
\* FirstMissLateHit: the first lookup errs (also an early retry) and the later one finds A.
RowHasId == CASE Scenario = "NoDispatchId" -> FALSE
              [] Scenario = "PromptOnlyId" -> Mode # "TwoLookups"
              [] Scenario = "FirstMissLateHit" -> Mode \notin {"SingleDecision", "EarlyRetry"}
              [] OTHER -> TRUE
\* A Herdr watcher resumes past the closed turn's range and never reads it.
WatcherReads == Scenario \notin {"PromptOnlyId", "FirstMissLateHit"}
\* Native custody holds the primary row from registration; a watcher pass may also see its turn.
WatcherScenario == Scenario = "WatcherRace"
WatcherMayClear == WatcherScenario /\ (~Primary \/ Mode = "NoWatcherClearGate")
\* The watcher keeps the work of a row without a dispatch id, as before native recording.
WatcherMayComplete == \/ WatcherScenario /\ (~Primary \/ Mode = "NoWatcherWorkGate")
                      \/ ~RowHasId /\ WatcherReads /\ Mode # "GateAll"
Expected == IF EmptyBody THEN "EmptyResponse" ELSE "Delivered"

BaseInit == /\ outcome = "None" /\ row = TRUE /\ cleared = FALSE
        /\ stage = "Pending" /\ ended = FALSE /\ recorded = FALSE
        /\ rows = 0 /\ scope = "None" /\ sched = "None" /\ schedWrites = 0
        /\ afterClear = FALSE /\ deleted = FALSE /\ acked = FALSE
        /\ booted = TRUE /\ crashed = FALSE
        /\ nativeWork = FALSE /\ watcherWork = FALSE /\ registry = "Free"
        /\ selector = "Empty" /\ inputView = "Waiting" /\ residueListed = FALSE

Init == BaseInit /\ view = "Dormant"

Commit == /\ booted /\ outcome = "None"
          /\ outcome' = IF Scenario = "Cancelled" THEN "Cancelled" ELSE "Executed"
          /\ UNCHANGED <<row, cleared, stage, ended, recorded, rows, scope, sched, schedWrites,
                         afterClear, deleted, acked, booted, crashed, nativeWork, watcherWork, registry, selector,
                         inputView, residueListed>>

AdjacentClear == /\ ClearScenario /\ row /\ ~deleted /\ stage = "Pending"
                 /\ row' = FALSE /\ cleared' = TRUE
                 /\ UNCHANGED <<outcome, stage, ended, recorded, rows, scope, sched, schedWrites,
                                afterClear, deleted, acked, booted, crashed, nativeWork, watcherWork, registry, selector,
                         inputView, residueListed>>

\* The watcher's terminal-commit epilogue clears the row it re-read by identity and nonce.
WatcherClear == /\ WatcherMayClear /\ booted /\ row /\ ~deleted
                /\ row' = FALSE /\ deleted' = TRUE
                /\ UNCHANGED <<outcome, cleared, stage, ended, recorded, rows, scope, sched, schedWrites,
                               afterClear, acked, booted, crashed, nativeWork, watcherWork, registry, selector,
                         inputView, residueListed>>

\* The watcher's streaming finalizer completes a work dispatch with its own body. Without a row
\* id that is the pre-existing path, whose body choice this model leaves out of scope.
WatcherCompleteWork == /\ WatcherMayComplete /\ booted /\ outcome = "Executed" /\ ~watcherWork
                       /\ watcherWork' = TRUE
                       /\ scope' = IF RowHasId THEN "Foreign" ELSE scope
                       /\ UNCHANGED <<outcome, row, cleared, stage, ended, recorded, rows, sched,
                                      schedWrites, afterClear, deleted, acked, booted, crashed,
                                      nativeWork, registry, selector,
                         inputView, residueListed>>

\* Live and boot share one rule: the current matching row, never a stale capture.
RowAvailable == row \/ (Mode = "CapturedFallback" /\ cleared)
Eligible == Primary /\ outcome = "Executed" /\ RowAvailable /\ Mode # "NoRecord"
            /\ ~(Mode = "SecondRegistryRead" /\ registry = "Held")
SessionMapReady == ~crashed
WritesText == Eligible /\ Readable /\ WriteOk /\ ~EmptyBody
              /\ (Scenario # "BootEmptySessionMap" \/ SessionMapReady \/ Mode # "MemorySessionOnly")
SettlesScheduled == Eligible /\ Readable /\ WriteOk /\ (Mode # "EmptyGate" \/ ~EmptyBody)
\* The run's own session becomes the channel's selector, with or without a body or a session map
\* entry; a channel cleared since the turn began keeps its empty selector.
StoresSelector == Eligible /\ Readable /\ WriteOk /\ ~cleared /\ Mode # "NoSelector"
\* Native completes only the dispatch its row names.
CompletesWork == Eligible /\ Readable /\ ~EmptyBody /\ DispatchTurn
                 /\ (RowHasId \/ Mode = "NativeWithoutId")

Residue == Scenario \in {"IntakeResidue", "UnreadableIntakeResidue", "HeldIntakeResidue",
                       "NotSentCopyIntakeResidue"}
ExactInput == Primary /\ Readable /\ Scenario # "ForeignInputSource"
MarksInputDone == ExactInput /\ outcome = "Executed" /\ row /\ ~cleared
                  /\ Mode # "NoInputReaction" /\ ~Residue

Record == /\ booted /\ outcome # "None" /\ stage = "Pending" /\ ~acked
          /\ (Scenario # "BootEmptySessionMap" \/ crashed)
          /\ (Scenario # "RegistryContended" \/ registry = "Held")
          /\ stage' = "Done" /\ ended' = TRUE
          /\ rows' = IF WritesText THEN 1 ELSE rows
          /\ scope' = IF WritesText
                       THEN (IF Mode = "RangeStartBeforeRun" THEN "Foreign" ELSE "Exact")
                       ELSE scope
          /\ sched' = IF SettlesScheduled /\ sched = "None" THEN Expected ELSE sched
          /\ schedWrites' = IF SettlesScheduled /\ sched = "None" THEN schedWrites + 1 ELSE schedWrites
          /\ recorded' = (recorded \/ (Eligible /\ Readable /\ WriteOk))
          /\ afterClear' = (afterClear \/ (Eligible /\ cleared))
          \* A re-run sees its own earlier completion; a second writer is counted separately.
          /\ nativeWork' = (nativeWork \/ CompletesWork)
          /\ selector' = IF StoresSelector THEN "Run" ELSE selector
          /\ inputView' = IF MarksInputDone THEN "Done" ELSE inputView
          /\ UNCHANGED <<outcome, row, cleared, deleted, acked, booted, crashed, watcherWork, registry, residueListed>>

DeleteRow == /\ booted /\ outcome # "None" /\ row /\ registry # "Held"
             /\ (stage = "Done" \/ Mode = "NoRecordOrdering")
             /\ row' = FALSE /\ deleted' = TRUE
             /\ UNCHANGED <<outcome, cleared, stage, ended, recorded, rows, scope, sched,
                            schedWrites, afterClear, acked, booted, crashed, nativeWork, watcherWork, registry, selector,
                         inputView, residueListed>>

Ack == /\ booted /\ outcome # "None" /\ ~row /\ ~acked
       /\ (stage = "Done" \/ Mode = "NoRecordOrdering")
       /\ acked' = TRUE
       /\ UNCHANGED <<outcome, row, cleared, stage, ended, recorded, rows, scope, sched,
                      schedWrites, afterClear, deleted, booted, crashed, nativeWork, watcherWork, registry, selector,
                         inputView, residueListed>>

\* A crash loses the in-memory stage; boot replays Record from the durable result.
Crash == /\ ~crashed /\ booted /\ ~acked
         /\ ((Scenario = "BootEmptySessionMap" /\ outcome = "Executed" /\ stage = "Pending")
             \/ (Scenario = "CrashAfterRecord" /\ stage = "Done" /\ row)
             \/ (Scenario = "CrashAfterDelete" /\ deleted))
         /\ crashed' = TRUE /\ booted' = FALSE /\ stage' = "Pending"
         /\ UNCHANGED <<outcome, row, cleared, ended, recorded, rows, scope, sched, schedWrites,
                        afterClear, deleted, acked, nativeWork, watcherWork, registry, selector,
                         inputView, residueListed>>

Boot == /\ crashed /\ ~booted /\ booted' = TRUE
        /\ UNCHANGED <<outcome, row, cleared, stage, ended, recorded, rows, scope, sched,
                       schedWrites, afterClear, deleted, acked, crashed, nativeWork, watcherWork, registry, selector,
                         inputView, residueListed>>

\* A foreign publication holds the shared history lock across the optional recorder read.
HoldRegistry == /\ Scenario = "RegistryContended" /\ outcome = "Executed" /\ registry = "Free"
                /\ registry' = "Held"
                /\ UNCHANGED <<outcome, row, cleared, stage, ended, recorded, rows, scope, sched,
                               schedWrites, afterClear, deleted, acked, booted, crashed, nativeWork, watcherWork, selector, inputView, residueListed>>

ReleaseRegistry == /\ registry = "Held" /\ stage = "Done" /\ registry' = "Released"
                   /\ UNCHANGED <<outcome, row, cleared, stage, ended, recorded, rows, scope, sched,
                                  schedWrites, afterClear, deleted, acked, booted, crashed, nativeWork, watcherWork, selector, inputView, residueListed>>

\* A prior generation left a waiting view after cleaning up the exact native execution.
ListResidue == /\ Residue /\ acked /\ outcome = "Executed" /\ inputView = "Waiting"
               /\ ~residueListed
               /\ residueListed' = TRUE
               /\ UNCHANGED <<outcome, row, cleared, stage, ended, recorded, rows, scope, sched,
                              schedWrites, afterClear, deleted, acked, booted, crashed, nativeWork,
                              watcherWork, registry, selector, inputView>>

\* Model the fresh target-locked read: the row and native custody are gone after ack.
\* The pending-start and queue probes are represented by HeldIntakeResidue.
\* A failed V2 re-read also holds the view. Clearing never adds Done.
\* NotSentCopyIntakeResidue: a not-sent copy of the input never acks cleanup; in the settled
\* generation it is no evidence, and only NotSentCopyHolds still counts it.
ResidueRecheckAllows == /\ ~row /\ acked
                        /\ Scenario \notin {"UnreadableIntakeResidue", "HeldIntakeResidue"}
                        /\ ~(Scenario = "NotSentCopyIntakeResidue" /\ Mode = "NotSentCopyHolds")
ClearResidue == /\ residueListed /\ ResidueRecheckAllows /\ inputView = "Waiting"
                /\ Mode # "NoResidueSweep"
                /\ inputView' = "Cleared"
                /\ UNCHANGED <<outcome, row, cleared, stage, ended, recorded, rows, scope, sched,
                               schedWrites, afterClear, deleted, acked, booted, crashed, nativeWork,
                               watcherWork, registry, selector, residueListed>>

BaseNext == Commit \/ AdjacentClear \/ WatcherClear \/ WatcherCompleteWork \/ Record \/ DeleteRow
            \/ Ack \/ Crash \/ Boot \/ HoldRegistry \/ ReleaseRegistry \/ ListResidue \/ ClearResidue
Next == BaseNext /\ UNCHANGED view
Spec == Init /\ [][Next]_vars /\ WF_base(Commit) /\ WF_base(Record) /\ WF_base(DeleteRow)
        /\ WF_base(Ack) /\ WF_base(Boot) /\ WF_base(WatcherCompleteWork)
        /\ WF_base(Crash) /\ WF_base(HoldRegistry) /\ WF_base(ReleaseRegistry)
        /\ WF_base(ListResidue) /\ WF_base(ClearResidue)

TranscriptRowAtMostOne == rows <= 1
\* Transcript and work completion are both written from the run's own body only.
NoForeignBody == scope # "Foreign"
NoTranscriptForEmpty == EmptyBody => rows = 0
ScheduledAtMostOnce == schedWrites <= 1
ScheduledMatchesBody == sched # "None" => sched = Expected
NoRecordForCancelledOrFollower == (outcome = "Cancelled" \/ ~Primary) => (rows = 0 /\ sched = "None")
NoResurrectionAfterClear == ~afterClear
NoCleanupBeforeRecordStage == deleted => ended
WorkCount == (IF nativeWork THEN 1 ELSE 0) + (IF watcherWork THEN 1 ELSE 0)
\* Exactly one writer per turn: native for a row with an id, the watcher for one without.
WorkAtMostOnce == WorkCount <= 1

CleanupEventuallyEnds == outcome # "None" ~> acked
ScheduledEventuallySettles == (outcome = "Executed" /\ Primary /\ Readable /\ WriteOk /\ ~ClearScenario)
                              ~> sched = Expected
TranscriptEventuallyRecorded == (outcome = "Executed" /\ Primary /\ Readable /\ WriteOk
                                 /\ ~ClearScenario /\ ~EmptyBody) ~> rows = 1
WorkEventuallyCompleted == (outcome = "Executed" /\ DispatchTurn) ~> WorkCount >= 1
SelectorNotRevivedAfterClear == cleared => selector = "Empty"
\* A fresh session's first turn is the only writer of its selector: the bridge postlude is skipped.
SelectorEventuallyStored == (outcome = "Executed" /\ Primary /\ Readable /\ WriteOk /\ ~ClearScenario)
                            ~> selector = "Run"
InputDoneNeedsExactExecution == inputView = "Done" => (outcome = "Executed" /\ ExactInput /\ ~cleared)
IntakeResidueNeedsRecheck == inputView = "Cleared" => (residueListed /\ ResidueRecheckAllows)
InputEventuallyDone == (outcome = "Executed" /\ ExactInput /\ ~ClearScenario /\ ~Residue)
                       ~> inputView = "Done"
SettledIntakeResidueEventuallyClears == (Residue /\ acked /\ outcome = "Executed")
                                        ~> inputView = "Cleared"
RestartViewFrame == UNCHANGED base
RestartViewInit ==
    /\ BaseInit
    /\ \E target \in {"Original", "Promoted", "Unbound"} :
       view = [target |-> target, published |-> FALSE, receipt |-> FALSE,
           archived |-> FALSE, active |-> TRUE, restarted |-> FALSE, owed |-> "None",
           marker |-> IF target = "Unbound" THEN "Foreign" ELSE "Original",
           marked |-> FALSE, lost |-> FALSE, fails |-> FALSE,
           removed |-> 0, completed |-> 0, touchedOther |-> FALSE]
ViewTargetExact == view.target \in {"Original", "Promoted"}
ViewPublish ==
    /\ RestartViewFrame /\ view.active /\ ~view.published
    /\ view' = [view EXCEPT !.published = TRUE]
ViewReceipt ==
    /\ RestartViewFrame /\ view.active /\ view.published /\ ~view.receipt
    /\ view' = [view EXCEPT !.receipt = TRUE]
ViewOwe ==
    /\ RestartViewFrame /\ view.active /\ view.receipt /\ ViewTargetExact /\ view.owed = "None"
    /\ ~view.archived
    /\ view' = [view EXCEPT !.owed = "ViewOwed"]
ViewArchive ==
    /\ RestartViewFrame /\ view.active /\ ~view.archived
    /\ (view.receipt \/ Mode = "ArchiveBeforeReceipt")
    /\ (~ViewTargetExact \/ view.owed # "None" \/ Mode \in {"ArchiveWithoutView", "ArchiveBeforeReceipt"})
    /\ view' = [view EXCEPT !.archived = TRUE]
ViewCrash ==
    /\ RestartViewFrame /\ view.archived /\ ~view.restarted
    /\ view' = [view EXCEPT !.active = FALSE, !.restarted = TRUE]
ViewBoot ==
    /\ RestartViewFrame /\ ~view.active
    /\ view' = [view EXCEPT !.active = TRUE]
ViewOtherMarker ==
    /\ RestartViewFrame /\ ViewTargetExact /\ ~view.marked /\ view.receipt
    /\ \E owner \in {"Successor", "Foreign", "Deleted"} :
       view' = [view EXCEPT !.marker = owner, !.marked = TRUE]
ViewRestFailure ==
    /\ RestartViewFrame /\ view.active /\ view.owed = "ViewOwed"
    /\ view.marker = "Original" /\ ~view.fails
    /\ view' = [view EXCEPT !.fails = TRUE]
ViewApply ==
    /\ RestartViewFrame /\ view.active /\ view.receipt /\ view.owed = "ViewOwed"
    /\ (view.marker = "Original" \/ (Mode = "UnfencedView" /\ view.marker = "Successor"))
    /\ \E ack \in BOOLEAN :
       view' = [view EXCEPT !.marker = "Done",
           !.removed = IF view.marker = "Original" THEN @ + 1 ELSE @,
           !.completed = IF view.marker = "Original" THEN @ + 1 ELSE @,
           !.owed = IF ack THEN "Settled" ELSE @, !.lost = ~ack,
           !.touchedOther = @ \/ view.marker # "Original"]
ViewVerify ==
    /\ RestartViewFrame /\ view.active /\ view.owed = "ViewOwed"
    /\ view.marker # "Original"
    /\ (Mode # "UnfencedView" \/ view.marker # "Successor")
    /\ view' = [view EXCEPT !.owed = "Settled"]
RestartViewNext == \/ ViewPublish \/ ViewReceipt \/ ViewOwe \/ ViewArchive \/ ViewCrash \/ ViewBoot
                   \/ ViewOtherMarker \/ ViewRestFailure \/ ViewApply \/ ViewVerify
                   \/ UNCHANGED vars
RestartViewSpec == RestartViewInit /\ [][RestartViewNext]_vars
    /\ WF_vars(ViewPublish) /\ WF_vars(ViewReceipt) /\ WF_vars(ViewOwe) /\ WF_vars(ViewArchive)
    /\ WF_vars(ViewBoot) /\ WF_vars(ViewApply) /\ WF_vars(ViewVerify)
RestartViewReceiptBeforeArchive == view.archived => view.receipt
RestartViewOwedBeforeArchive == (view.archived /\ view.receipt /\ ViewTargetExact) => view.owed # "None"
RestartViewSuccessorUntouched == ~view.touchedOther
RestartViewNoOverpost == /\ view.removed <= 1 /\ view.completed <= 1
                        /\ (view.completed > 0 => ViewTargetExact /\ view.receipt /\ view.published)
RestartViewSettles == (view.archived /\ ViewTargetExact) ~> (view.owed = "Settled")

=============================================================================
