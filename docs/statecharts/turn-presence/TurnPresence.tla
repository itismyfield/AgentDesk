-------------------------- MODULE TurnPresence --------------------------
EXTENDS Naturals, TLC
CONSTANTS AdmissionMode, FinalMode, Grace
VARIABLES running, process, phase, identity, progress, epoch, row, changed, bumped, before, after,
          pinned, retry, accepted, busy, unknownTicks, notice, published,
          wrongAdmission, wrongPublication, publishedInput, absence, history
coreVars == <<running, process, phase, identity, progress, epoch, row, changed, bumped, before, after,
          pinned, retry, accepted, busy, unknownTicks, notice, published,
          wrongAdmission, wrongPublication, publishedInput, absence>>
vars == <<coreVars, history>>
\* Identity 0 is the original; 1 changes session, 2..6 owner/nonce/turn/source/core.
\* Identity never wraps while an old proof exists; progress may cycle forever.
Snapshot == [boot |-> process, id |-> identity, tick |-> progress, ownerEpoch |-> epoch, row |-> row]
HealthyOpen == running /\ row = "present"
Same(a, b, mode) ==
    /\ a.row = "present" /\ b.row = "present"
    /\ a.boot = b.boot /\ a.ownerEpoch = b.ownerEpoch
    /\ IF mode = "name" THEN (a.id = 1) = (b.id = 1) ELSE a.id = b.id
    /\ (mode # "strict" \/ a.tick = b.tick)
CoreInit ==
    /\ running = TRUE /\ process = 0
    /\ phase = "begin" /\ identity = 0 /\ progress = 0 /\ epoch = 0
    /\ row = "present" /\ changed = FALSE /\ bumped = FALSE
    /\ before = Snapshot /\ after = Snapshot /\ pinned = Snapshot
    /\ retry = 0 /\ accepted = FALSE /\ busy = FALSE
    /\ unknownTicks = 0 /\ notice = FALSE /\ published = FALSE
    /\ wrongAdmission = FALSE /\ wrongPublication = FALSE /\ publishedInput = Snapshot /\ absence = FALSE
Progress == /\ progress' = 1 - progress
            /\ UNCHANGED <<phase, identity, epoch, row, changed, bumped, before, after,
                 pinned, retry, accepted, busy, unknownTicks, notice, published,
                 wrongAdmission, wrongPublication, publishedInput, absence>>
    /\ UNCHANGED <<running, process>>

ChangeIdentity ==
    /\ ~changed /\ identity' \in 1..6 /\ changed' = TRUE
    /\ UNCHANGED <<phase, progress, epoch, row, bumped, before, after, pinned, retry,
         accepted, busy, unknownTicks, notice, published, wrongAdmission, wrongPublication, publishedInput, absence>>
    /\ UNCHANGED <<running, process>>

UnrelatedEpochBump ==
    /\ ~bumped /\ epoch' = 1 /\ bumped' = TRUE
    /\ UNCHANGED <<phase, identity, progress, row, changed, before, after, pinned, retry,
         accepted, busy, unknownTicks, notice, published, wrongAdmission, wrongPublication, publishedInput, absence>>
    /\ UNCHANGED <<running, process>>

ReadFail ==
    /\ row = "present" /\ ~changed /\ changed' = TRUE /\ row' \in {"unreadable", "missing"}
    /\ UNCHANGED <<phase, identity, progress, epoch, bumped, before, after,
         pinned, retry, accepted, busy, unknownTicks, notice, published,
         wrongAdmission, wrongPublication, publishedInput, absence>>
    /\ UNCHANGED <<running, process>>

ReadRecover ==
    /\ phase = "begin" /\ row # "present" /\ row' = "present"
    /\ UNCHANGED <<phase, identity, progress, epoch, changed, bumped, before, after,
         pinned, retry, accepted, busy, unknownTicks, notice, published,
         wrongAdmission, wrongPublication, publishedInput, absence>>
    /\ UNCHANGED <<running, process>>

Begin ==
    /\ phase = "begin"
    /\ phase' = ("collect-before")
    /\ retry' = (0)
    /\ published' = (FALSE)
    /\ absence' = FALSE
    /\ UNCHANGED <<identity, progress, epoch, row, changed, bumped, before, after, pinned, accepted, busy, unknownTicks, notice, wrongAdmission, wrongPublication>>
    /\ UNCHANGED publishedInput
    /\ UNCHANGED <<running, process>>

CollectBefore ==
    /\ phase = "collect-before"
    /\ before' = (Snapshot)
    /\ phase' = ("collect-after")
    /\ UNCHANGED <<identity, progress, epoch, row, changed, bumped, after, pinned, retry, accepted, busy, unknownTicks, notice, published, wrongAdmission, wrongPublication, publishedInput, absence>>
    /\ UNCHANGED <<running, process>>

CollectAfter ==
    /\ phase = "collect-after"
    /\ after' = (Snapshot)
    /\ phase' = ("admit")
    /\ UNCHANGED <<identity, progress, epoch, row, changed, bumped, before, pinned, retry, accepted, busy, unknownTicks, notice, published, wrongAdmission, wrongPublication, publishedInput, absence>>
    /\ UNCHANGED <<running, process>>

Retry ==
    /\ phase = "admit" /\ ~Same(before, after, AdmissionMode) /\ retry = 0 /\ before.row = "present" /\ after.row = "present"
    /\ phase' = ("collect-before")
    /\ retry' = (1)
    /\ UNCHANGED <<identity, progress, epoch, row, changed, bumped, before, after, pinned, accepted, busy, unknownTicks, notice, published, wrongAdmission, wrongPublication, publishedInput, absence>>
    /\ UNCHANGED <<running, process>>

Admit ==
    /\ phase = "admit" /\ Same(before, after, AdmissionMode)
    /\ accepted' = (TRUE)
    /\ pinned' = (before)
    /\ phase' = ("read-open")
    /\ wrongAdmission' = (wrongAdmission \/ before.id # after.id)
    /\ UNCHANGED <<identity, progress, epoch, row, changed, bumped, before, after, retry, busy, unknownTicks, notice, published, wrongPublication, absence>>
    /\ UNCHANGED publishedInput
    /\ UNCHANGED <<running, process>>

RejectAdmission ==
    /\ phase = "admit" /\ ~Same(before, after, AdmissionMode) /\ (retry = 1 \/ before.row # "present" \/ after.row # "present")
    /\ accepted' = (FALSE)
    /\ phase' = ("unbound-before")
    /\ UNCHANGED <<identity, progress, epoch, row, changed, bumped, before, after, pinned, retry, busy, unknownTicks, notice, published, wrongAdmission, wrongPublication, publishedInput, absence>>
    /\ UNCHANGED <<running, process>>

CollectUnboundBefore ==
    /\ phase = "unbound-before"
    /\ before' = (Snapshot)
    /\ phase' = ("unbound-after")
    /\ UNCHANGED <<identity, progress, epoch, row, changed, bumped, after, pinned, retry, accepted, busy, unknownTicks, notice, published, wrongAdmission, wrongPublication, publishedInput, absence>>
    /\ UNCHANGED <<running, process>>

CollectUnboundAfter ==
    /\ phase = "unbound-after"
    /\ after' = (Snapshot)
    /\ phase' = ("unbound")
    /\ UNCHANGED <<identity, progress, epoch, row, changed, bumped, before, pinned, retry, accepted, busy, unknownTicks, notice, published, wrongAdmission, wrongPublication, publishedInput, absence>>
    /\ UNCHANGED <<running, process>>

ObserveUnknown ==
    /\ phase = "unbound"
    /\ busy' = (FALSE)
    /\ unknownTicks' = (IF unknownTicks < Grace THEN unknownTicks + 1 ELSE Grace)
    /\ notice' = (unknownTicks + 1 >= Grace)
    /\ absence' = (before.row = "missing" /\ after.row = "missing" /\ row = "missing")
    /\ phase' = ("begin")
    /\ UNCHANGED <<identity, progress, epoch, row, changed, bumped, before, after, pinned, retry, accepted, published, wrongAdmission, wrongPublication>>
    /\ UNCHANGED publishedInput
    /\ UNCHANGED <<running, process>>

ReadOpen ==
    /\ phase = "read-open"
    /\ busy' = (TRUE)
    /\ unknownTicks' = (0)
    /\ notice' = (FALSE)
    /\ absence' = (FALSE)
    /\ phase' = ("publication-before")
    /\ UNCHANGED <<identity, progress, epoch, row, changed, bumped, before, after, pinned, retry, accepted, published, wrongAdmission, wrongPublication>>
    /\ UNCHANGED publishedInput
    /\ UNCHANGED <<running, process>>

PublicationBefore ==
    /\ phase = "publication-before"
    /\ before' = (Snapshot)
    /\ phase' = ("publication-after")
    /\ UNCHANGED <<identity, progress, epoch, row, changed, bumped, after, pinned, retry, accepted, busy, unknownTicks, notice, published, wrongAdmission, wrongPublication, publishedInput, absence>>
    /\ UNCHANGED <<running, process>>

PublicationAfter ==
    /\ phase = "publication-after"
    /\ after' = (Snapshot)
    /\ phase' = ("publication-pair")
    /\ UNCHANGED <<identity, progress, epoch, row, changed, bumped, before, pinned, retry, accepted, busy, unknownTicks, notice, published, wrongAdmission, wrongPublication, publishedInput, absence>>
    /\ UNCHANGED <<running, process>>

PublicationPair ==
    /\ phase = "publication-pair"
    /\ phase' = (IF Same(before, after, IF AdmissionMode = "name" THEN "name" ELSE "projection") /\ Same(pinned, after, IF AdmissionMode = "name" THEN "name" ELSE "projection") THEN "publication-final" ELSE "begin")
    /\ UNCHANGED <<identity, progress, epoch, row, changed, bumped, before, after, pinned, retry, accepted, busy, unknownTicks, notice, published, wrongAdmission, wrongPublication, publishedInput, absence>>
    /\ UNCHANGED <<running, process>>

FinalCheckAndPublish ==
    /\ phase = "publication-final"
    /\ publishedInput' = Snapshot
    /\ published' = (Same(pinned, Snapshot, FinalMode))
    /\ wrongPublication' = (wrongPublication \/ (Same(pinned, Snapshot, FinalMode) /\ pinned.id # identity))
    /\ phase' = ("begin")
    /\ UNCHANGED <<identity, progress, epoch, row, changed, bumped, before, after, pinned, retry, accepted, busy, unknownTicks, notice, wrongAdmission, absence>>
    /\ UNCHANGED <<running, process>>

\* Restart discards the in-memory reading; a new process collects the surviving row again.
Crash ==
    /\ running /\ ~changed
    /\ running' = FALSE /\ changed' = TRUE /\ phase' = "down"
    /\ accepted' = FALSE /\ busy' = FALSE /\ published' = FALSE /\ absence' = FALSE
    /\ unknownTicks' = 0 /\ notice' = FALSE
    /\ UNCHANGED <<process, identity, progress, epoch, row, bumped, before, after,
         pinned, retry, wrongAdmission, wrongPublication, publishedInput>>
Boot ==
    /\ ~running /\ phase = "down"
    /\ running' = TRUE /\ process' = 1 /\ phase' = "begin"
    /\ UNCHANGED <<identity, progress, epoch, row, changed, bumped, before, after,
         pinned, retry, accepted, busy, unknownTicks, notice, published,
         wrongAdmission, wrongPublication, publishedInput, absence>>

Work == Boot \/ Begin \/ CollectBefore \/ CollectAfter \/ Retry \/ Admit \/ RejectAdmission
        \/ CollectUnboundBefore \/ CollectUnboundAfter \/ ObserveUnknown \/ ReadOpen
        \/ PublicationBefore \/ PublicationAfter \/ PublicationPair \/ FinalCheckAndPublish
CoreNext == Work \/ Crash \/ Progress \/ ChangeIdentity \/ UnrelatedEpochBump \/ ReadFail \/ ReadRecover
Init == CoreInit /\ history = "outside-retired-presence-scenario"
Next == CoreNext /\ UNCHANGED history
Spec == Init /\ [][Next]_vars /\ WF_coreVars(Work)
NoWrongAdmission == ~wrongAdmission
NoWrongPublication == ~wrongPublication
NoOldProofAfterObservedBoundary == published =>
    publishedInput.id = pinned.id /\ publishedInput.boot = pinned.boot /\ publishedInput.row = "present" /\ publishedInput.ownerEpoch = pinned.ownerEpoch
\* Check only the original healthy epoch: true boundary/read faults retain ordinary Unknown.
NoProgressIdentityUnknown == (identity = 0 /\ row = "present" /\ ~bumped /\ ~changed) => unknownTicks = 0
NoProgressIdentityNotice == (identity = 0 /\ row = "present" /\ ~bumped /\ ~changed) => ~notice
NoAbsenceFromPresentOrUnreadRow == absence => before.row = "missing" /\ after.row = "missing"
EventuallyStableBusy == (<>[] HealthyOpen) => <>[] (accepted /\ busy /\ ~notice)
PublicationContinues == (<>[] HealthyOpen) => []<> published

\* The separate scenario keeps the identity/publication checks above unchanged. It models the
\* durable marker history that the Unbound Herdr absence branch consumes after retirement.
HistoryInitAt(initial) ==
    /\ CoreInit
    /\ history = [stage |-> IF initial = "empty" THEN "empty" ELSE "retired",
                   row |-> IF initial = "empty" THEN "missing" ELSE "retired",
                   runtime |-> IF initial = "retired" THEN "codex_tui" ELSE "none",
                   legacyRuntime |-> IF initial = "fallback" THEN "codex_tui" ELSE "none",
                   host |-> IF initial = "empty" THEN "absent" ELSE "herdr",
                   rowNonce |-> IF initial = "empty" THEN 0 ELSE 1,
                   diskNonce |-> IF initial = "empty" THEN 0 ELSE 1,
                   tmuxProbe |-> "missing", liveProcess |-> FALSE, inflight |-> FALSE,
                   settled |-> FALSE, up |-> TRUE, reconciled |-> TRUE,
                   restarted |-> FALSE, evaluated |-> FALSE, activity |-> "unknown",
                   input |-> FALSE, started |-> FALSE, markerChanged |-> FALSE,
                   cleanupNonce |-> IF initial = "empty" THEN 0 ELSE 1, removedLive |-> FALSE, removedForeign |-> FALSE,
                   sweepEligible |-> FALSE]
HistoryInit == HistoryInitAt("empty")
HistoryQuiet == history.tmuxProbe = "missing" /\ ~history.liveProcess /\ ~history.inflight
MarkerReadable == history.runtime # "unreadable" /\ history.legacyRuntime # "unreadable"
ExpectedMarker == history.runtime \in {"none", "codex_tui"}
    /\ history.legacyRuntime \in {"none", "codex_tui"}
    /\ (history.runtime = "codex_tui" \/ history.legacyRuntime = "codex_tui")
ExactCleanup == history.host = "herdr" /\ history.diskNonce = history.cleanupNonce
    /\ history.rowNonce = history.cleanupNonce /\ MarkerReadable /\ ExpectedMarker
    /\ HistoryQuiet
\* The unsafe mode is a guard-removal mutant, never a production policy.
RemoveMarker(mode) == mode = "unsafe" \/ (mode = "cleanup" /\ ExactCleanup)
MarkerAbsent == history.runtime = "none" /\ history.legacyRuntime = "none"
HistoryAbsent == history.row = "retired" /\ history.settled /\ HistoryQuiet
    /\ history.host \in {"absent", "herdr"}
    /\ history.runtime = "none" /\ history.legacyRuntime = "none"

\* first_input.rs:220-224 writes codex_tui for the earlier TUI incarnation.
TUILaunch ==
    /\ history.stage = "empty" /\ history.up /\ history.reconciled
    /\ history' = [history EXCEPT !.stage = "tui", !.runtime = "codex_tui"]
    /\ UNCHANGED coreVars
\* herdr_launch.rs:474-490 commits Pending before stamping the host and nonce.
HerdrFreshLaunch ==
    /\ history.stage = "tui" /\ history.up /\ history.reconciled
    /\ history' = [history EXCEPT !.stage = "fresh-cleanup", !.row = "pending",
                     !.host = "herdr", !.rowNonce = 1, !.diskNonce = 1, !.cleanupNonce = 1]
    /\ UNCHANGED coreVars
\* The same logical source authority serializes the final marker checks and unlink.
FreshMarkerCleanup(mode) ==
    /\ history.stage = "fresh-cleanup" /\ history.up /\ history.reconciled
    /\ LET remove == RemoveMarker(mode)
       IN history' = [history EXCEPT
            !.stage = IF mode = "cleanup" /\ ~ExactCleanup /\ ~MarkerAbsent THEN "held" ELSE "pending",
            !.runtime = IF remove THEN "none" ELSE @,
            !.legacyRuntime = IF remove THEN "none" ELSE @,
            !.removedLive = @ \/ (remove /\ (history.row = "bound" \/ ~HistoryQuiet)),
            !.removedForeign = @ \/ (remove /\ ~ExactCleanup)]
    /\ UNCHANGED coreVars
HerdrBind ==
    /\ history.stage = "pending" /\ history.up /\ history.reconciled
    /\ history' = [history EXCEPT !.stage = "running", !.row = "bound"]
    /\ UNCHANGED coreVars
ExecutionEnds ==
    /\ history.stage = "running" /\ history.up /\ history.reconciled
    /\ history' = [history EXCEPT !.stage = "ended"]
    /\ UNCHANGED coreVars
\* herdr_terminate.rs:223-236 changes the hosted state after an end proof.
ConfirmRetired ==
    /\ history.stage = "ended" /\ HistoryQuiet /\ history.up /\ history.reconciled
    /\ history' = [history EXCEPT !.stage = "retired", !.row = "retired"]
    /\ UNCHANGED coreVars
\* Capture represents a caller's exact retired execution; a successor can win before unlink.
CaptureRetiredCleanup ==
    /\ history.row = "retired" /\ ~history.settled /\ history.up /\ history.reconciled
    /\ history.cleanupNonce # history.rowNonce
    /\ history' = [history EXCEPT !.cleanupNonce = history.rowNonce]
    /\ UNCHANGED coreVars
RetiredCleanup(mode) ==
    /\ history.row = "retired" /\ ~history.settled /\ history.up /\ history.reconciled
    /\ history.cleanupNonce = history.rowNonce
    /\ LET remove == RemoveMarker(mode)
       IN history' = [history EXCEPT
            !.settled = mode = "legacy" \/ remove
                \/ (history.runtime = "none" /\ history.legacyRuntime = "none"),
            !.runtime = IF remove THEN "none" ELSE @,
            !.legacyRuntime = IF remove THEN "none" ELSE @,
            !.removedLive = @ \/ (remove /\ (history.row = "bound" \/ ~HistoryQuiet)),
            !.removedForeign = @ \/ (remove /\ ~ExactCleanup)]
    /\ UNCHANGED coreVars
\* Rows and files survive restart. The independent orphan sweep is optional below.
HistoryRestart ==
    /\ history.up /\ ~history.restarted /\ ~history.started
    /\ history' = [history EXCEPT !.up = FALSE, !.reconciled = FALSE,
                     !.restarted = TRUE, !.evaluated = FALSE, !.activity = "unknown"]
    /\ UNCHANGED coreVars
HistoryBoot ==
    /\ ~history.up
    /\ history' = [history EXCEPT !.up = TRUE]
    /\ UNCHANGED coreVars
RestartReconcileRetired ==
    /\ history.up /\ ~history.reconciled /\ history.row = "retired"
    /\ history' = [history EXCEPT !.reconciled = TRUE, !.settled = FALSE,
                     !.cleanupNonce = history.rowNonce]
    /\ UNCHANGED coreVars
RestartReconcileOther ==
    /\ history.up /\ ~history.reconciled /\ history.row # "retired"
    /\ history' = [history EXCEPT !.reconciled = TRUE]
    /\ UNCHANGED coreVars
NewInput ==
    /\ history.row \in {"bound", "retired"} /\ ~history.input /\ history.up
    /\ history' = [history EXCEPT !.input = TRUE]
    /\ UNCHANGED coreVars
PresenceEvaluate ==
    /\ history.row = "retired" /\ history.settled /\ history.up /\ history.reconciled
    /\ ~history.started
    /\ history' = [history EXCEPT !.evaluated = TRUE,
                     !.activity = IF HistoryAbsent THEN "idle" ELSE "unknown"]
    /\ UNCHANGED coreVars
\* owner_input.rs:670-686 and queue_dispatch.rs:244-268 require Idle before start.
StartNewInput ==
    /\ history.input /\ ~history.started /\ history.evaluated /\ history.activity = "idle"
    /\ history.up /\ history.reconciled
    /\ history' = [history EXCEPT !.started = TRUE, !.row = "pending",
                     !.rowNonce = 2, !.diskNonce = 2, !.evaluated = FALSE]
    /\ UNCHANGED coreVars
\* Enum values, decode failures, nonce changes and local live slots are distinct witnesses.
ForeignRuntimeMarker ==
    /\ history.row \in {"retired", "pending"} /\ ~history.markerChanged /\ ~history.started
    /\ \E kind \in {"process_backend", "claude_tui", "legacy_tmux_wrapper", "unrecognized", "unreadable"}, location \in {"current", "legacy"}:
        history' = [history EXCEPT !.runtime = IF location = "current" THEN kind ELSE @,
                     !.legacyRuntime = IF location = "legacy" THEN kind ELSE @,
                     !.markerChanged = TRUE, !.evaluated = FALSE]
    /\ UNCHANGED coreVars
ForeignHostMarker ==
    /\ history.row \in {"retired", "pending"} /\ ~history.markerChanged /\ ~history.started
    /\ history' = [history EXCEPT !.host = "process", !.markerChanged = TRUE,
                     !.evaluated = FALSE]
    /\ UNCHANGED coreVars
SuccessorNonce ==
    /\ history.row = "retired" /\ ~history.markerChanged /\ ~history.started
    /\ history' = [history EXCEPT !.row = "bound", !.rowNonce = 2, !.diskNonce = 2,
                     !.runtime = "codex_tui", !.markerChanged = TRUE, !.evaluated = FALSE]
    /\ UNCHANGED coreVars
LiveSlotAppears ==
    /\ history.row = "retired" /\ ~history.markerChanged /\ ~history.started
    /\ \E slot \in {"tmux", "probe-failed", "process", "inflight"}:
        history' = [history EXCEPT !.tmuxProbe = IF slot = "tmux" THEN "present" ELSE IF slot = "probe-failed" THEN "failed" ELSE "missing",
                     !.liveProcess = slot = "process", !.inflight = slot = "inflight",
                     !.markerChanged = TRUE, !.evaluated = FALSE]
    /\ ~HistoryQuiet'
    /\ UNCHANGED coreVars
\* A stale cleanup still performs the exact final guard under the source authority.
StaleCleanupAttempt(mode) ==
    /\ history.markerChanged /\ ~history.started /\ history.up /\ history.reconciled
    /\ LET remove == RemoveMarker(mode)
       IN history' = [history EXCEPT !.runtime = IF remove THEN "none" ELSE @,
            !.legacyRuntime = IF remove THEN "none" ELSE @,
            !.removedLive = @ \/ (remove /\ (history.row = "bound" \/ ~HistoryQuiet)),
            !.removedForeign = @ \/ (remove /\ ~ExactCleanup)]
    /\ UNCHANGED coreVars
\* Existing orphan sweep requires another dead cleanup and sufficiently old files; no fairness
\* is assumed for it. Its broad live-Herdr policy is an existing path outside this fix.
SweepBecomesEligible ==
    /\ history.restarted /\ ~history.sweepEligible /\ ~history.started
    /\ history' = [history EXCEPT !.sweepEligible = TRUE]
    /\ UNCHANGED coreVars
ExistingOrphanSweep ==
    /\ history.sweepEligible /\ history.row = "retired" /\ HistoryQuiet
    /\ ~history.started /\ history.runtime # "none"
    /\ history' = [history EXCEPT !.runtime = "none", !.legacyRuntime = "none", !.host = "absent", !.diskNonce = 0,
                     !.evaluated = FALSE]
    /\ UNCHANGED coreVars
HistoryDone == history.started /\ UNCHANGED vars
HistoryWork(mode) == TUILaunch \/ HerdrFreshLaunch \/ FreshMarkerCleanup(mode) \/ HerdrBind
    \/ ExecutionEnds \/ ConfirmRetired \/ CaptureRetiredCleanup \/ RetiredCleanup(mode)
    \/ HistoryBoot \/ RestartReconcileRetired \/ RestartReconcileOther \/ NewInput
    \/ PresenceEvaluate \/ StartNewInput
HistoryNext(mode) == HistoryWork(mode) \/ HistoryRestart \/ HistoryDone
HistoryFair(mode) == WF_vars(TUILaunch) /\ WF_vars(HerdrFreshLaunch)
    /\ WF_vars(FreshMarkerCleanup(mode)) /\ WF_vars(HerdrBind) /\ WF_vars(ExecutionEnds)
    /\ WF_vars(ConfirmRetired) /\ WF_vars(CaptureRetiredCleanup) /\ WF_vars(RetiredCleanup(mode))
    /\ WF_vars(HistoryBoot) /\ WF_vars(RestartReconcileRetired) /\ WF_vars(RestartReconcileOther)
    /\ WF_vars(NewInput) /\ WF_vars(PresenceEvaluate) /\ WF_vars(StartNewInput)
RetiredPresenceBeforeSpec == HistoryInit /\ [][HistoryNext("legacy")]_vars /\ HistoryFair("legacy")
RetiredPresenceCleanupSpec == HistoryInit /\ [][HistoryNext("cleanup")]_vars /\ HistoryFair("cleanup")
RetiredPresenceRestartBeforeSpec == HistoryInitAt("retired")
    /\ [][HistoryNext("legacy")]_vars /\ HistoryFair("legacy")
RetiredPresenceRestartFixedSpec == HistoryInitAt("retired")
    /\ [][HistoryNext("cleanup")]_vars /\ HistoryFair("cleanup")
RetiredPresenceFallbackFixedSpec == HistoryInitAt("fallback")
    /\ [][HistoryNext("cleanup")]_vars /\ HistoryFair("cleanup")
RetiredPresenceForeignSpec == HistoryInitAt("retired")
    /\ [][HistoryNext("cleanup") \/ ForeignRuntimeMarker \/ ForeignHostMarker
           \/ SuccessorNonce \/ LiveSlotAppears \/ StaleCleanupAttempt("cleanup")]_vars
RetiredPresenceUnsafeSpec == HistoryInitAt("retired")
    /\ [][HistoryNext("unsafe") \/ ForeignRuntimeMarker \/ ForeignHostMarker
           \/ SuccessorNonce \/ LiveSlotAppears \/ StaleCleanupAttempt("unsafe")]_vars
RetiredPresenceSweepSpec == HistoryInit
    /\ [][HistoryNext("legacy") \/ SweepBecomesEligible \/ ExistingOrphanSweep]_vars
    /\ HistoryFair("legacy")
RetiredOnlyQuietNotUnknown ==
    (history.row = "retired" /\ history.settled /\ HistoryQuiet
     /\ history.host = "herdr" /\ history.runtime \in {"none", "codex_tui"}
     /\ history.legacyRuntime \in {"none", "codex_tui"}
     /\ history.diskNonce = history.rowNonce /\ history.evaluated) => history.activity = "idle"
NoForeignMarkerAbsence ==
    (history.row = "retired" /\ history.evaluated
     /\ (history.host = "process" \/ history.runtime \in {"process_backend", "claude_tui", "legacy_tmux_wrapper", "unrecognized", "unreadable"}
          \/ history.legacyRuntime \in {"process_backend", "claude_tui", "legacy_tmux_wrapper", "unrecognized", "unreadable"}))
    => history.activity = "unknown"
NoLiveMarkerRemoval == ~history.removedLive
NoForeignMarkerRemoval == ~history.removedForeign
\* Stable owned scenario only: eventual end proof, boot/reconcile, presence sampling and input
\* scheduling are fair. A foreign successor or permanently unreadable input is not promised progress.
NewInputEventuallyStarts == history.input ~> history.started

WatchdogNative == {"claude_tui", "codex_tui"}
WatchdogInit ==
    /\ CoreInit
    /\ \E kind \in WatchdogNative \cup {"legacy_tmux_wrapper"}:
        history = [kind |-> kind, row |-> 1, pin |-> 0, step |-> "idle", absence |-> TRUE,
                   up |-> TRUE, restarted |-> FALSE, successor |-> FALSE,
                   entered |-> FALSE, verifiedNativeEntry |-> FALSE, attached |-> FALSE,
                   touchedOther |-> FALSE, settled |-> FALSE, input |-> FALSE, started |-> FALSE]
WatchdogPin ==
    /\ history.up /\ history.absence /\ history.step = "idle" /\ ~history.settled
    /\ history' = [history EXCEPT !.step = "pinned", !.pin = history.row]
WatchdogSuccessor ==
    /\ history.up /\ ~history.successor /\ ~history.started
    /\ history' = [history EXCEPT !.row = 2, !.successor = TRUE, !.settled = FALSE]
WatchdogDecide(mode) ==
    /\ history.up /\ history.step = "pinned"
    /\ LET verified == history.pin = history.row
           native == history.kind \in WatchdogNative
           retire == mode = "fixed" /\ verified /\ native
       IN history' = [history EXCEPT !.step = "idle",
            !.absence = IF retire THEN FALSE ELSE @,
            !.entered = @ \/ ~retire,
            !.verifiedNativeEntry = @ \/ (~retire /\ verified /\ native),
            !.attached = @ \/ (~retire /\ verified),
            !.touchedOther = @ \/ (retire /\ history.pin # history.row)]
WatchdogOwnerSettle ==
    /\ history.up /\ ~history.settled
    /\ IF history.kind \in WatchdogNative THEN ~history.attached ELSE history.attached
    /\ history' = [history EXCEPT !.settled = TRUE, !.absence = FALSE]
WatchdogNewInput ==
    /\ history.up /\ ~history.input
    /\ history' = [history EXCEPT !.input = TRUE]
WatchdogStart ==
    /\ history.up /\ history.input /\ history.settled /\ ~history.started
    /\ history' = [history EXCEPT !.started = TRUE]
WatchdogRestart ==
    /\ history.up /\ ~history.restarted /\ ~history.started
    /\ history' = [history EXCEPT !.up = FALSE, !.restarted = TRUE, !.step = "idle",
                     !.absence = FALSE, !.attached = FALSE]
WatchdogBoot ==
    /\ ~history.up
    /\ history' = [history EXCEPT !.up = TRUE]
WatchdogSweep ==
    /\ history.up /\ ~history.absence /\ ~history.settled /\ ~history.attached
    /\ history' = [history EXCEPT !.absence = TRUE]
WatchdogDone == history.started /\ UNCHANGED vars
WatchdogWork(mode) == WatchdogPin \/ WatchdogDecide(mode) \/ WatchdogOwnerSettle
    \/ WatchdogNewInput \/ WatchdogStart \/ WatchdogBoot \/ WatchdogSweep
WatchdogNext(mode) == /\ UNCHANGED coreVars
    /\ (WatchdogWork(mode) \/ WatchdogSuccessor \/ WatchdogRestart \/ WatchdogDone)
WatchdogFair(mode) == WF_history(WatchdogPin) /\ WF_history(WatchdogDecide(mode))
    /\ WF_history(WatchdogOwnerSettle) /\ WF_history(WatchdogNewInput)
    /\ WF_history(WatchdogStart) /\ WF_history(WatchdogBoot) /\ WF_history(WatchdogSweep)
WatchdogBeforeSpec == WatchdogInit /\ [][WatchdogNext("before")]_vars /\ WatchdogFair("before")
WatchdogFixedSpec == WatchdogInit /\ [][WatchdogNext("fixed")]_vars /\ WatchdogFair("fixed")
WatchdogNoNativeLegacyRebind == ~history.verifiedNativeEntry
WatchdogNoOtherEpisodeChange == ~history.touchedOther
WatchdogLegacyControlReaches ==
    history.kind = "legacy_tmux_wrapper" => <>history.entered
WatchdogNextInputStarts == history.input ~> history.started

\* Restart presence observes durable evidence twice before publishing. A single change
\* between reads represents inflight recovery, ownership, a new execution, or a read fault.
RestartTrace(kind, inventory, owner, inflight) ==
    [row |-> kind, inventory |-> inventory, owner |-> owner, inflight |-> inflight]
RestartInputs ==
    {RestartTrace("current", "present", "clear", FALSE),
     RestartTrace("read-failed", "absent", "clear", FALSE)}
    \cup {RestartTrace(kind, inventory, "clear", FALSE) :
           kind \in {"legacy-disconnected", "binding-history", "local-legacy-disconnected",
                    "routine-thread-settled", "routine-thread-running",
                    "routine-thread-active-row"},
           inventory \in {"absent", "present", "failed"}}
    \cup {RestartTrace(kind, "absent", "conflict", FALSE) :
           kind \in {"legacy-disconnected", "binding-history", "local-legacy-disconnected",
                    "routine-thread-settled", "routine-thread-running",
                    "routine-thread-active-row"}}
    \cup {RestartTrace(kind, "absent", "clear", TRUE) :
           kind \in {"legacy-disconnected", "binding-history"}}
    \* The local Legacy row survives idle cleanup. The remaining pane has a terminal scheduled
    \* delivery and a binding-only claim (session_idle_cleanup.rs:212, unbound/live.rs:576-595).
    \cup {RestartTrace("local-legacy-disconnected", "completed-scheduled", owner, inflight) :
           owner \in {"clear", "conflict"}, inflight \in BOOLEAN}
RestartPresenceInit ==
    /\ CoreInit
    /\ \E e \in RestartInputs:
        history = [phase |-> "down", observed |-> e, before |-> e, after |-> e,
                   changed |-> FALSE, reconnected |-> FALSE, activity |-> "unknown",
                   reason |-> "session_identity_unresolved", input |-> FALSE,
                   started |-> FALSE, waitingTicks |-> 0, notice |-> FALSE]
\* runtime_bootstrap.rs:311, runtime_bootstrap/o_writer_host.rs:435
RestartPresenceBoot ==
    /\ history.phase = "down"
    /\ history' = [history EXCEPT !.phase = "collect-first"]
\* activity/unbound/live.rs:470-499 samples rows, inventory and owners.
RestartCollectFirst ==
    /\ history.phase = "collect-first"
    /\ history' = [history EXCEPT !.phase = "collect-again", !.before = history.observed]
\* activity/unbound/live.rs:500-504 samples rows and owners again.
RestartCollectAgain ==
    /\ history.phase = "collect-again"
    /\ history' = [history EXCEPT !.phase = "publish", !.after = history.observed]
\* activity/unbound/live.rs:508-520, 745-758 compare the inputs across reads and at publication.
RestartInputsChange ==
    /\ history.phase \in {"collect-again", "publish"} /\ ~history.changed
    /\ \E e \in RestartInputs \ {history.observed}:
        history' = [history EXCEPT !.observed = e, !.changed = TRUE,
                                   !.reconnected = FALSE, !.waitingTicks = 0,
                                   !.notice = FALSE]
\* activity.rs:489-506 admits a current watcher, hosted execution or verified inflight turn.
RestartReconnect ==
    /\ history.phase # "down" /\ history.observed.row = "current" /\ ~history.reconnected
    /\ history' = [history EXCEPT !.reconnected = TRUE, !.waitingTicks = 0, !.notice = FALSE]
RestartStable == history.before = history.after /\ history.after = history.observed
RestartAbsent(e) ==
    /\ e.owner = "clear" /\ ~e.inflight
    /\ \/ /\ e.row \in {"legacy-disconnected", "binding-history", "local-legacy-disconnected",
                       "routine-thread-settled"}
          /\ e.inventory = "absent"
       \/ e.row = "local-legacy-disconnected" /\ e.inventory = "completed-scheduled"
\* activity/unbound/live.rs:573-620 filters local completed reservations before the verdict.
\* activity/unbound/live.rs:936-938, 953-976 fence and publish the result.
RestartPublish ==
    /\ history.phase = "publish"
    /\ LET e == history.observed
           result == IF ~RestartStable THEN "superseded"
                     ELSE IF history.reconnected THEN "transcript"
                     ELSE IF RestartAbsent(e) THEN "no_session"
                     ELSE IF e.row = "read-failed" \/ e.inventory = "failed" THEN "session_probe_failed"
                     ELSE IF e.owner = "conflict" \/ (e.row # "current" /\ e.inventory \in {"present", "completed-scheduled"})
                          THEN "watcher_unbound"
                     ELSE "session_identity_unresolved"
       IN history' = [history EXCEPT !.phase = IF result = "superseded" THEN "collect-first" ELSE "settled",
            !.activity = CASE result = "no_session" -> "idle"
                           [] result = "transcript" -> "read-transcript"
                           [] OTHER -> "unknown",
            !.reason = result]
\* activity.rs:540-556 judges the admitted transcript.
RestartReadTranscript ==
    /\ history.activity = "read-transcript"
    /\ \E result \in {"open", "closed", "binding_unreadable"}:
        history' = [history EXCEPT !.reason = result,
            !.activity = CASE result = "closed" -> "idle"
                           [] result = "open" -> "busy"
                           [] OTHER -> "unknown"]
\* supervisor.rs:433-456 samples a channel again after admission changes.
RestartReadmitted ==
    /\ history.phase = "settled" /\ history.reconnected
    /\ history.reason = "session_identity_unresolved"
    /\ history' = [history EXCEPT !.phase = "collect-first"]
\* supervisor.rs:794-821 observes the oldest waiting input.
RestartInput ==
    /\ history.phase # "down" /\ ~history.input
    /\ history' = [history EXCEPT !.input = TRUE]
\* supervisor.rs:676-679, 706-717 wake the queue after the Idle confirmation.
RestartStart ==
    /\ history.input /\ ~history.started /\ history.reason = "no_session"
    /\ history' = [history EXCEPT !.started = TRUE]
RestartNoticeEligible == history.phase = "settled" /\ history.input
    /\ history.activity = "unknown" /\ history.reason # "session_identity_unresolved"
\* unknown_notice.rs:155-163, 238-250 track grace from affected input.
RestartNoticeTick ==
    /\ RestartNoticeEligible /\ history.waitingTicks < Grace
    /\ history' = [history EXCEPT !.waitingTicks = @ + 1]
\* supervisor.rs:575-582 sends a notice through the fenced effect.
RestartNotice ==
    /\ RestartNoticeEligible /\ history.waitingTicks = Grace /\ ~history.notice
    /\ history' = [history EXCEPT !.notice = TRUE]
RestartPresenceNext ==
    /\ UNCHANGED coreVars
    /\ RestartPresenceBoot \/ RestartCollectFirst \/ RestartCollectAgain \/ RestartPublish
       \/ RestartInputsChange \/ RestartReconnect \/ RestartReadmitted \/ RestartReadTranscript
       \/ RestartInput \/ RestartStart \/ RestartNoticeTick \/ RestartNotice
RestartPresenceSpec == RestartPresenceInit /\ [][RestartPresenceNext]_vars
    /\ WF_history(RestartPresenceBoot) /\ WF_history(RestartCollectFirst) /\ WF_history(RestartCollectAgain)
    /\ WF_history(RestartPublish) /\ WF_history(RestartStart) /\ WF_history(RestartReadmitted)
    /\ WF_history(RestartReadTranscript)
RestartNoUnsafeAbsence == (history.reason = "no_session") =>
    RestartStable /\ RestartAbsent(history.observed) /\ history.activity = "idle"
RestartNoticeAfterWaiting ==
    /\ (~history.input => history.waitingTicks = 0)
    /\ (history.notice => RestartNoticeEligible /\ history.waitingTicks = Grace)
RestartAbsentInputStarts ==
    (<>[] (RestartAbsent(history.observed) /\ history.input)) => <>history.started
RestartLocalScheduledInputStarts ==
    (<>[] (history.observed.row = "local-legacy-disconnected"
       /\ history.observed.inventory = "completed-scheduled" /\ history.observed.owner = "clear"
       /\ ~history.observed.inflight /\ history.input)) => <>history.started
RestartReconnectedReadsTranscript ==
    (<>[] history.reconnected) => <>(history.reason \in {"open", "closed", "binding_unreadable"})

ReleaseInit ==
    /\ CoreInit
    /\ \E pane \in BOOLEAN, hook \in {"absent", "same-turn", "other-turn"}:
        history = [phase |-> "open", pane |-> pane, hook |-> hook,
                   boundary |-> FALSE, change |-> "none", sampled |-> "none",
                   answer |-> "unknown", published |-> "unknown"]

ReleaseCapture ==
    /\ history.phase = "open"
    /\ history' = [history EXCEPT !.phase = "captured"]

ReleaseApply ==
    /\ history.phase = "captured"
    /\ \E exact \in BOOLEAN:
        history' = [history EXCEPT !.phase = "observe",
            !.boundary = exact /\ history.change \in {"none", "hook"}]

ReleaseStopArrives ==
    /\ history.phase \in {"open", "captured", "observe"}
    /\ history.hook = "absent" /\ history.change = "none"
    /\ history' = [history EXCEPT !.hook = "same-turn"]

ReleaseChange ==
    /\ history.phase \in {"captured", "observe", "publish"}
    /\ history.change = "none"
    /\ \E kind \in {"successor", "source", "generation", "revision", "hook"}:
        history' = [history EXCEPT !.change = kind]

ReleaseSameBoundary == history.boundary /\ history.change \in {"none", "hook"}
ReleaseSameStop == history.hook = "same-turn" /\ history.change # "hook"

ReleaseObserve ==
    /\ history.phase = "observe"
    /\ history' = [history EXCEPT !.phase = "publish", !.sampled = history.change,
            !.answer = CASE history.change = "successor" -> "busy"
              [] ReleaseSameBoundary /\ (IF FinalMode = "pane" THEN history.pane ELSE ReleaseSameStop) -> "idle"
              [] OTHER -> "unknown"]

ReleasePublish ==
    /\ history.phase = "publish"
    /\ LET current == history.change = history.sampled
                     \/ (history.change = "hook" /\ (FinalMode = "pane" \/ history.answer # "idle"))
       IN history' = [history EXCEPT !.phase = IF current THEN "settled" ELSE "observe",
                      !.published = IF current THEN history.answer ELSE "unknown"]

ReleaseNext ==
    /\ UNCHANGED coreVars
    /\ ReleaseCapture \/ ReleaseApply \/ ReleaseStopArrives
       \/ ReleaseChange \/ ReleaseObserve \/ ReleasePublish

ReleaseIdleNeedsSameStop == history.published = "idle" => ReleaseSameBoundary /\ ReleaseSameStop
ReleaseSameStopSettles ==
    (history.phase = "settled" /\ ReleaseSameBoundary /\ ReleaseSameStop) => history.published = "idle"
ReleaseProtectsSuccessor ==
    (history.phase = "settled" /\ history.change = "successor") => history.published = "busy"

TprPeriodicInit ==
    /\ CoreInit
    /\ \E origin \in {"fresh", "retained-unpublished", "retained-pinned"}, exact \in BOOLEAN:
        history = [origin |-> origin, exact |-> exact, phase |-> "scan",
                   checkedAgain |-> FALSE, tailStarts |-> 0, recovery |-> FALSE]

TprPeriodicScan ==
    /\ history.phase = "scan"
    /\ LET retained == history.origin = "retained-unpublished" /\ history.exact
           fresh == history.origin = "fresh" /\ AdmissionMode = "legacy-periodic-tail"
       IN history' = [history EXCEPT !.phase = "observed",
               !.tailStarts = IF (retained \/ fresh) /\ @ = 0 THEN 1 ELSE @,
               !.recovery = history.origin = "retained-pinned" /\ history.exact]

TprPeriodicRecheck ==
    /\ history.phase = "observed" /\ ~history.checkedAgain
    /\ history' = [history EXCEPT !.phase = "scan", !.checkedAgain = TRUE]

TprPeriodicDone == history.phase = "observed" /\ history.checkedAgain /\ UNCHANGED history

TprPeriodicNext ==
    /\ UNCHANGED coreVars
    /\ (TprPeriodicScan \/ TprPeriodicRecheck \/ TprPeriodicDone)

TprPeriodicSpec == TprPeriodicInit /\ [][TprPeriodicNext]_vars

TprPeriodicNoFreshTail == history.origin = "fresh" => history.tailStarts = 0
TprPeriodicOnlyExactResumes ==
    /\ history.tailStarts > 0 => history.origin = "retained-unpublished" /\ history.exact
    /\ history.recovery => history.origin = "retained-pinned" /\ history.exact
TprPeriodicKeepsRetained ==
    (history.phase = "observed" /\ history.exact) =>
       /\ (history.origin = "retained-unpublished" => history.tailStarts = 1)
       /\ (history.origin = "retained-pinned" => history.recovery)
=============================================================================
