----------------------------- MODULE RoutineRun -----------------------------
EXTENDS Naturals, Sequences
CONSTANTS Mode, Policy, PrejudgeEnabled

VARIABLE s
vars == <<s>>
Terminal == {"succeeded", "failed", "interrupted", "skipped", "paused"}
Unsent == {"none", "input_pending", "accepted", "NotSent", "retry_scheduled"}

Owned == {"owned_thread", "owned_dm"}
\* The surface a routine turn runs on: its own thread or DM, or its agent's shared primary channel.
Init == \E c1, noReply, held, verified \in BOOLEAN, owned \in Owned,
           busy \in (IF Mode = "headless" THEN BOOLEAN ELSE {FALSE}),
           fault \in (IF Mode = "thread" THEN {"none", "transient", "permanent"} ELSE {"none"}):
 s = [mode |-> Mode,
             scope |-> IF Mode \in {"headless", "channel"} THEN "shared_primary"
                       ELSE IF Mode = "thread" THEN owned ELSE "none",
             actor |-> "original", hArrived |-> 0, hQueued |-> 0, hDone |-> 0,
             humanBusy |-> busy, deferTries |-> 0, threadFault |-> fault, primaryFallback |-> FALSE,
             runRow |-> "none", primaryRow |-> "kept", status |-> "running", action |-> IF Mode = "script" THEN "complete" ELSE "agent",
             input |-> "none", queued |-> FALSE, acceptedTurns |-> 0,
             lateAcceptedTurns |-> 0, expired |-> FALSE, recorded |-> FALSE,
             notified |-> FALSE, retryCount |-> 0, sharedDestroyed |-> FALSE, recovering |-> FALSE,
             keyPending |-> FALSE, outcomeKind |-> "pending", reason |-> "none",
             prejudgeDone |-> (~PrejudgeEnabled \/ Mode = "script"),
             prejudgeCalls |-> 0, prejudgeResult |-> "none",
             c1 |-> c1, noReply |-> noReply, replayHeld |-> held,
             bodyPosts |-> 0, rawHash |-> 17, restarted |-> FALSE, recoverySettled |-> FALSE, episodePresent |-> TRUE,
             drainMarker |-> FALSE, drainRequired |-> FALSE, receiptVerified |-> verified]

CompleteScript ==
    /\ ~s.recovering
    /\ s.status = "running" /\ s.action = "complete" /\ s.input = "none"
    /\ s' = [s EXCEPT !.status = "succeeded", !.recorded = TRUE, !.outcomeKind = "script"]

SkipOrPause ==
    /\ ~s.recovering
    /\ s.status = "running" /\ s.action \in {"agent", "complete"} /\ s.input = "none"
    /\ \E result \in {"skipped", "paused"}:
         s' = [s EXCEPT !.status = result,
                        !.action = IF result = "paused" THEN "pause" ELSE "skip",
                        !.recorded = TRUE, !.notified = result = "paused", !.outcomeKind = "script"]

\* A busy primary mailbox or an unavailable thread admits nothing; neither falls back to primary.
Admit ==
    /\ ~s.recovering
    /\ s.status = "running" /\ s.input = "none" /\ ~s.expired /\ s.prejudgeDone
    /\ (s.action = "agent" \/ (Mode = "script" /\ Policy = "script_agent"))
    /\ ~s.humanBusy
    /\ (s.threadFault = "none" \/ Policy = "primary_fallback")
    /\ s' = [s EXCEPT !.input = "input_pending", !.queued = TRUE, !.action = "agent",
                      !.primaryFallback = s.threadFault # "none",
                      !.scope = IF s.threadFault # "none" THEN "shared_primary" ELSE @]

\* The routine turn holds its channel mailbox from submission until the run closes.
RoutineHolds == s.input \in {"MayHaveSent", "started"}
                /\ (s.status = "running" \/ Policy = "no_release")

HumanArrive ==
    /\ Mode = "headless" /\ s.hArrived < 2
    /\ s' = [s EXCEPT !.hArrived = @ + 1, !.hQueued = @ + 1]

HumanProcess ==
    /\ s.hQueued > 0 /\ ~RoutineHolds
    /\ s' = [s EXCEPT !.hQueued = @ - 1, !.hDone = @ + 1,
                      !.actor = IF @ = "retired" THEN "replaced" ELSE @]

HumanFinish == s.humanBusy /\ s' = [s EXCEPT !.humanBusy = FALSE]

\* One start-deferral retry of the same run against the same surface.
DeferStart ==
    /\ ~s.recovering /\ s.status = "running" /\ s.input = "none" /\ s.deferTries < 2
    /\ (s.humanBusy \/ s.threadFault = "transient")
    /\ s' = [s EXCEPT !.deferTries = @ + 1]

ThreadRecover == s.threadFault = "transient" /\ s' = [s EXCEPT !.threadFault = "none"]

\* The turn's completion ends and removes the run's own session row, and no other row. A run
\* interrupted by a restart never reaches its completion; its row is left to the stale-session GC.
CloseRunRow ==
    /\ s.runRow = "active" /\ s.status \in Terminal /\ s.status # "interrupted"
    /\ Policy # "no_row_close"
    /\ s' = [s EXCEPT !.runRow = "removed",
                      !.primaryRow = IF Policy = "wide_row_close" THEN "removed" ELSE @]

\* Only a routine-owned thread or DM actor retires; the shared primary actor stays even when idle.
RetireActor ==
    /\ s.status \in Terminal /\ s.actor = "original" /\ s.acceptedTurns > 0
    /\ s.hQueued = 0 /\ ~s.humanBusy /\ ~RoutineHolds
    /\ (s.scope \in Owned \/ (Policy = "retire_shared" /\ s.scope = "shared_primary"))
    /\ s' = [s EXCEPT !.actor = "retired"]

OwnerAccept ==
    /\ ~s.recovering
    /\ s.status = "running" /\ s.input = "input_pending" /\ ~s.expired
    /\ Policy # "before_held"
    /\ s' = [s EXCEPT !.input = "accepted"]

RefuseBeforeKey ==
    /\ ~s.recovering
    /\ s.status = "running" /\ s.input = "accepted" /\ ~s.expired
    /\ s' = [s EXCEPT !.input = "NotSent"]

RearmKnownUnsent ==
    /\ ~s.recovering
    /\ s.status = "running" /\ s.input = "NotSent" /\ ~s.expired
    /\ s' = [s EXCEPT !.input = "accepted"]

Submit ==
    /\ s.status = "running" /\ s.input = "accepted" /\ s.queued
    /\ s.acceptedTurns < 2
    /\ \E accepted \in {0, 1}:
         s' = [s EXCEPT !.input = "MayHaveSent", !.queued = FALSE,
                        !.acceptedTurns = @ + accepted, !.keyPending = accepted = 0,
                        !.runRow = IF Mode = "headless" THEN "active" ELSE @]

ObserveAccepted ==
    /\ ~s.recovering
    /\ s.status = "running" /\ s.input = "MayHaveSent" /\ s.acceptedTurns > 0 /\ ~s.keyPending
    /\ s' = [s EXCEPT !.input = "started"]

ObserveNotSent ==
    /\ ~s.recovering
    /\ s.status = "running" /\ s.input = "MayHaveSent" /\ s.keyPending
    /\ s' = [s EXCEPT !.input = "NotSent", !.queued = TRUE, !.keyPending = FALSE]

NativeAccept ==
    /\ s.keyPending /\ s.input \in {"MayHaveSent", "cancelled"}
    /\ s.acceptedTurns < 2
    /\ s' = [s EXCEPT !.keyPending = FALSE, !.acceptedTurns = @ + 1,
                      !.lateAcceptedTurns = @ + IF s.status \in Terminal /\ s.input = "cancelled" THEN 1 ELSE 0]

CompleteAgent ==
    /\ ~s.recovering
    /\ s.status = "running" /\ s.input = "started"
    /\ s' = [s EXCEPT !.status = "succeeded", !.recorded = TRUE, !.outcomeKind = "agent",
                      !.bodyPosts = IF s.c1 /\ s.noReply THEN 0 ELSE 1]

ProviderFailure ==
    /\ ~s.recovering
    /\ s.status = "running" /\ s.input = "started"
    /\ IF Policy = "before_retry" /\ s.retryCount = 0 /\ ~s.expired
       THEN s' = [s EXCEPT !.input = "retry_scheduled", !.retryCount = 1]
       ELSE s' = [s EXCEPT !.status = "failed", !.recorded = TRUE, !.notified = TRUE]

RetryStarted ==
    /\ ~s.recovering
    /\ s.status = "running" /\ s.input = "retry_scheduled" /\ ~s.expired
    /\ s' = [s EXCEPT !.input = "accepted", !.queued = TRUE]

ResendUnknown ==
    /\ ~s.recovering
    /\ Policy = "resend_unknown" /\ s.status = "running" /\ ~s.expired
    /\ s.input = "MayHaveSent" /\ s.retryCount = 0
    /\ s' = [s EXCEPT !.input = "accepted", !.queued = TRUE, !.retryCount = 1]

Expire ==
    /\ ~s.recovering
    /\ s.status = "running" /\ ~s.expired
    /\ s' = [s EXCEPT !.expired = TRUE]

CancelUnsentAtDeadline ==
    /\ ~s.recovering
    /\ s.status = "running" /\ s.expired /\ s.input \in Unsent
    /\ ~(Policy = "before_held" /\ s.input = "input_pending")
    /\ IF Policy = "no_deadline_cancel" /\ s.queued
       THEN s' = [s EXCEPT !.status = "failed", !.input = "accepted",
                          !.recorded = TRUE, !.notified = TRUE]
       ELSE s' = [s EXCEPT !.status = "failed", !.input = "cancelled", !.queued = FALSE,
                          !.recorded = TRUE, !.notified = TRUE]

CloseUncertainAtDeadline ==
    /\ ~s.recovering
    /\ s.status = "running" /\ s.expired /\ s.input \in {"MayHaveSent", "started"}
    /\ s' = [s EXCEPT !.status = "failed", !.recorded = TRUE, !.notified = TRUE]

DropHeld ==
    /\ ~s.recovering
    /\ Policy = "drop_held" /\ s.status = "running" /\ s.input = "input_pending"
    /\ s' = [s EXCEPT !.status = "failed", !.input = "cancelled", !.queued = FALSE]

LateDispatch ==
    /\ s.status \in Terminal /\ s.queued /\ s.acceptedTurns < 2
    /\ s' = [s EXCEPT !.input = "MayHaveSent", !.queued = FALSE,
                      !.acceptedTurns = @ + 1, !.lateAcceptedTurns = @ + 1, !.keyPending = FALSE]

Prejudge ==
    /\ ~s.recovering /\ ~s.expired /\ s.status = "running"
    /\ Mode # "script" /\ PrejudgeEnabled /\ ~s.prejudgeDone
    /\ s.action = "agent" /\ s.input = "none" /\ s.prejudgeCalls = 0
    /\ \E result \in {"rc0_no", "rc0_yes", "rc2", "rc3"}:
         IF result = "rc0_no"
         THEN s' = [s EXCEPT !.prejudgeDone = TRUE, !.prejudgeCalls = 1,
                            !.prejudgeResult = result, !.status = "skipped", !.action = "skip",
                            !.reason = "prejudge_no_work", !.outcomeKind = "script", !.recorded = TRUE]
         ELSE s' = [s EXCEPT !.prejudgeDone = TRUE, !.prejudgeCalls = 1, !.prejudgeResult = result]

FailureKinds == {"thread_setup_permanent", "js_error", "migration_invalid", "command_nonzero",
                 "deferral_exhausted", "primary_busy", "thread_unavailable"}
FailBeforeSubmit(kind) ==
    /\ ~s.recovering /\ s.status = "running" /\ s.input = "none"
    /\ kind \in FailureKinds
    /\ (kind # "command_nonzero" \/ Mode = "script")
    /\ (kind # "primary_busy" \/ (s.humanBusy /\ s.deferTries = 2))
    /\ (kind # "thread_unavailable" \/ (s.threadFault = "transient" /\ s.deferTries = 2))
    /\ s' = [s EXCEPT !.status = "failed", !.reason = kind,
                      !.recorded = TRUE, !.notified = TRUE, !.outcomeKind = "failed"]

ConsumeCommand ==
    /\ ~s.recovering /\ ~s.expired /\ s.status = "running" /\ s.prejudgeDone
    /\ s.action = "agent" /\ s.input = "none"
    /\ s' = [s EXCEPT !.status = "succeeded", !.recorded = TRUE,
                      !.action = IF Policy = "consumed_as_agent" THEN "agent" ELSE "complete",
                      !.outcomeKind = IF Policy = "consumed_as_agent" THEN "agent" ELSE "command_consumed"]

CancelAfterKey ==
    /\ Policy = "cancel_after_key" /\ s.status = "running"
    /\ (s.expired \/ s.recovering) /\ s.input = "MayHaveSent" /\ s.keyPending
    /\ s' = [s EXCEPT !.status = "failed", !.input = "cancelled", !.queued = FALSE,
                      !.recorded = TRUE, !.notified = TRUE, !.recovering = FALSE]

TeardownChannel ==
    /\ Policy = "channel_teardown" /\ Mode = "channel"
    /\ s.status \in Terminal /\ ~s.sharedDestroyed
    /\ s' = [s EXCEPT !.sharedDestroyed = TRUE]

AwaitHeld ==
    /\ ~s.recovering
    /\ Policy = "before_held" /\ s.status = "running" /\ s.input = "input_pending"
    /\ UNCHANGED s

BeginRecovery ==
    /\ s.status = "running" /\ ~s.recovering
    /\ s' = [s EXCEPT !.recovering = TRUE]

RecoverWithdraw ==
    /\ s.status = "running" /\ s.recovering /\ s.input \in Unsent
    /\ ~(Policy = "no_recovery_cancel" /\ s.queued)
    /\ s' = [s EXCEPT !.input = "cancelled", !.queued = FALSE]

RecoverUnsent ==
    /\ s.status = "running" /\ s.recovering /\ s.input = "cancelled"
    /\ s' = [s EXCEPT !.status = "interrupted", !.recorded = TRUE,
                      !.notified = TRUE, !.recovering = FALSE]

RecoverWithoutWithdraw ==
    /\ Policy = "no_recovery_cancel"
    /\ s.status = "running" /\ s.recovering /\ s.input \in Unsent /\ s.queued
    /\ s' = [s EXCEPT !.status = "interrupted", !.input = "accepted",
                      !.recorded = TRUE, !.notified = TRUE, !.recovering = FALSE]

RecoverUncertain ==
    /\ s.status = "running" /\ s.recovering /\ s.input \in {"MayHaveSent", "started"}
    /\ s' = [s EXCEPT !.status = "interrupted", !.recorded = TRUE,
                      !.notified = TRUE, !.recovering = FALSE]

AwaitRecoveryCommit == s.status = "running" /\ s.recovering /\ UNCHANGED s
RecoveryFinish == RecoverWithdraw \/ RecoverUnsent \/ RecoverWithoutWithdraw \/ RecoverUncertain
RestartCompleted ==
    /\ s.status = "succeeded" /\ s.outcomeKind = "agent" /\ ~s.restarted
    /\ \E drain \in BOOLEAN:
         s' = [s EXCEPT !.restarted = TRUE, !.recovering = TRUE, !.drainMarker = drain, !.drainRequired = drain]
RestoreCompleted ==
    /\ s.status = "succeeded" /\ s.recovering
    /\ s.receiptVerified
    /\ ~(Policy = "before_drain_settlement" /\ s.drainMarker /\ s.c1 /\ s.noReply)
    /\ s' = [s EXCEPT !.recovering = FALSE, !.recoverySettled = TRUE, !.episodePresent = s.replayHeld,
                      !.drainMarker = FALSE,
                      !.bodyPosts = IF Policy = "before_recovery_presentation" /\ s.c1 /\ s.noReply
                                   THEN @ + 1 ELSE @]
ConsumeUnverifiedMarker ==
    /\ Policy = "before_receipt_check" /\ s.recovering /\ s.drainMarker
    /\ s.c1 /\ s.noReply /\ ~s.receiptVerified
    /\ s' = [s EXCEPT !.drainMarker = FALSE]
Restart == s.status = "running" /\ UNCHANGED s
Done == s.status \in Terminal /\ UNCHANGED s

Finish == CompleteScript \/ SkipOrPause \/ CompleteAgent \/ ProviderFailure
          \/ CancelUnsentAtDeadline \/ CloseUncertainAtDeadline \/ DropHeld \/ CancelAfterKey
          \/ (\E kind \in FailureKinds: FailBeforeSubmit(kind)) \/ ConsumeCommand
Next == Prejudge \/ Admit \/ OwnerAccept \/ RefuseBeforeKey \/ RearmKnownUnsent \/ Submit
        \/ NativeAccept \/ ObserveAccepted \/ ObserveNotSent \/ RetryStarted \/ ResendUnknown
        \/ Expire \/ Finish \/ BeginRecovery \/ RecoveryFinish \/ AwaitRecoveryCommit
        \/ LateDispatch \/ TeardownChannel \/ AwaitHeld \/ Restart \/ RestartCompleted \/ RestoreCompleted \/ ConsumeUnverifiedMarker \/ Done
        \/ HumanArrive \/ HumanProcess \/ HumanFinish \/ DeferStart \/ ThreadRecover \/ RetireActor
        \/ CloseRunRow
Spec == Init /\ [][Next]_vars /\ WF_vars(Expire) /\ WF_vars(Finish)
        /\ WF_vars(RecoveryFinish) /\ WF_vars(RestoreCompleted)
        /\ WF_vars(HumanProcess) /\ WF_vars(RetireActor) /\ WF_vars(CloseRunRow)

NoDuplicateTurn == s.acceptedTurns <= 1
SuccessfulAgentExactlyOne == (s.status = "succeeded" /\ s.outcomeKind = "agent") => s.acceptedTurns = 1
ScriptHasNoAgentTurn == (Mode = "script" \/ s.action \in {"skip", "pause"}) => s.acceptedTurns = 0
NoSilentLoss == s.status \in Terminal =>
                  (s.recorded /\ (s.status \in {"failed", "interrupted", "paused"} => s.notified))
TerminalLeavesNothingQueued == s.status \in Terminal => ~s.queued
PrejudgeAtMostOnce == s.prejudgeCalls <= 1
ScriptHasNoPrejudge == Mode = "script" => s.prejudgeCalls = 0
PrejudgeSkipHasNoAgent == s.reason = "prejudge_no_work" =>
                           (s.status = "skipped" /\ s.acceptedTurns = 0 /\ ~s.queued)
CommandConsumedHasNoAgent == s.outcomeKind = "command_consumed" => s.acceptedTurns = 0
NoLateDispatch == s.lateAcceptedTurns = 0
SharedSessionPreserved == ~s.sharedDestroyed
NoReplyRecoveryBodyZero == (s.c1 /\ s.noReply) => s.bodyPosts = 0
RecoveryPreservesRaw == s.rawHash = 17
HeldEpisodeSurvives == s.replayHeld => s.episodePresent
PrimaryActorPreserved == s.scope = "shared_primary" => s.actor = "original"
NoPrimaryFallback == ~s.primaryFallback
HumanInputsConserved == s.hDone + s.hQueued = s.hArrived
PrimaryRowKept == s.primaryRow = "kept"
EveryRunTerminates == <>(s.status \in Terminal)
RunRowRemoved == (s.runRow = "active" /\ s.status \in Terminal /\ s.status # "interrupted")
                   ~> (s.runRow = "removed")
HumanInputsEventuallyProcessed == <>[](s.hQueued = 0)
OwnedSurfaceRetires == (s.scope \in Owned /\ s.status \in Terminal /\ s.acceptedTurns > 0)
                         ~> (s.actor = "retired")
QuietRestartEventuallySettles == (s.c1 /\ s.noReply /\ s.restarted /\ s.receiptVerified) ~> s.recoverySettled
UnverifiedReceiptKeepsMarker == (s.c1 /\ s.noReply /\ s.drainRequired /\ ~s.receiptVerified) => s.drainMarker

\* One routine and at most two runs, including closed history.
PlacementSelectors == {"none", "worker-label", "runner", "leader", "missing"}
PlacementApiNodes == {"leader", "full_standby"}

PlacementInit ==
    \E due, enabled, online \in BOOLEAN:
        s = [selector |-> "none", due |-> due, enabled |-> enabled,
             workerOnline |-> online, runs |-> <<>>, claimPins |-> <<>>, read |-> {}]

PlacementPatch ==
    \E selector \in PlacementSelectors:
        s' = [s EXCEPT !.selector = selector]

PlacementWorkerUpdate == s' = [s EXCEPT !.workerOnline = ~@]

PlacementSnapshot(entry, claimant) ==
    LET target == IF s.selector = "worker-label" THEN "runner" ELSE s.selector
        local == target = claimant
        ready == IF entry = "hook" THEN "unknown" ELSE "ready"
    IN [selector |-> s.selector, executionInstance |-> claimant,
        executionReady |-> ready, requestedReady |-> IF local THEN ready ELSE "unknown",
        requestedStatus |-> CASE local -> "local"
                             [] target = "runner" -> IF s.workerOnline THEN "online" ELSE "offline"
                             [] target = "leader" -> "online"
                             [] OTHER -> target,
        fallback |-> IF local \/ target = "none" THEN "none" ELSE "placement_inactive"]

PlacementInFlight == {i \in 1..Len(s.runs): s.runs[i].status = "running"}

PlacementClaim(entry, claimant) ==
    /\ s.enabled /\ PlacementInFlight = {} /\ Len(s.runs) < 2
    /\ LET pin == PlacementSnapshot(entry, claimant)
       IN s' = [s EXCEPT !.runs = Append(@, [status |-> "running", entry |-> entry, pin |-> pin]),
                         !.claimPins = Append(@, pin)]

PlacementScheduled == s.due /\ PlacementClaim("scheduled", "leader")
PlacementManual == \E node \in PlacementApiNodes: PlacementClaim("manual", node)
PlacementHook == \E node \in PlacementApiNodes: PlacementClaim("hook", node)

PlacementClose ==
    \E i \in PlacementInFlight, due \in BOOLEAN:
        s' = [s EXCEPT !.runs[i].status = "closed", !.due = due]

PlacementRead ==
    \E i \in 1..Len(s.runs):
        s' = [s EXCEPT !.read = {[id |-> i, pin |-> s.runs[i].pin]}]

PlacementNext ==
    PlacementPatch \/ PlacementWorkerUpdate \/ PlacementScheduled \/ PlacementManual
    \/ PlacementHook \/ PlacementClose \/ PlacementRead

PlacementSpec == PlacementInit /\ [][PlacementNext]_vars

PlacementOneInFlight == \A i, j \in PlacementInFlight: i = j
PlacementPinsImmutable ==
    /\ Len(s.runs) = Len(s.claimPins)
    /\ \A i \in 1..Len(s.runs): s.runs[i].pin = s.claimPins[i]
    /\ \A read \in s.read: read.pin = s.claimPins[read.id]
PlacementLegacyExecution ==
    \A i \in 1..Len(s.runs):
        LET run == s.runs[i]
        IN /\ (run.entry = "scheduled" => run.pin.executionInstance = "leader")
           /\ (run.entry \in {"manual", "hook"} => run.pin.executionInstance \in PlacementApiNodes)
           /\ (run.entry = "hook" => run.pin.executionReady = "unknown")
           /\ (run.pin.selector = "none" => run.pin.fallback = "none")
\* Two KST windows with a closed slot before, between, and after them. Clock slots
\* abstract weekday and time comparisons. A claim can wait while the clock advances.
WindowEnd == [slot \in 0..4 |-> IF slot \in {1, 3} THEN slot + 1 ELSE 0]
WindowCanCheck == WindowEnd[s.now] # 0 /\ s.now >= s.quietUntil

WindowInit ==
    s = [now |-> 0, quietUntil |-> 0, phase |-> "idle", entry |-> "none",
         seen |-> 0, pending |-> 0, pendingEnd |-> 0, calledAt |-> {},
         quietCheck |-> FALSE, fires |-> [end \in {2, 4} |-> 0],
         duplicateDetection |-> FALSE, restarted |-> FALSE]

WindowAdvance == s.now < 4 /\ s' = [s EXCEPT !.now = @ + 1]

WindowClaim(entry) ==
    /\ s.phase = "idle"
    /\ s' = [s EXCEPT !.phase = "claimed", !.entry = entry]

WindowSkip ==
    /\ s.phase = "claimed" /\ ~WindowCanCheck
    /\ s' = [s EXCEPT !.phase = "idle"]

WindowCheck ==
    /\ s.phase = "claimed" /\ WindowCanCheck
    /\ \E detected \in 0..2:
        s' = [s EXCEPT !.calledAt = @ \cup {s.now},
                       !.quietCheck = @ \/ s.now < s.quietUntil,
                       !.pending = detected, !.pendingEnd = WindowEnd[s.now],
                       !.phase = IF detected \in {0, s.seen} THEN "idle" ELSE "ready"]

WindowSubmit ==
    /\ s.phase = "ready"
    /\ s' = [s EXCEPT !.phase = "submitted"]

WindowFail ==
    /\ s.phase \in {"ready", "submitted"}
    /\ s' = [s EXCEPT !.phase = "idle"]

WindowSettle ==
    /\ s.phase = "submitted"
    /\ s' = [s EXCEPT !.phase = "idle", !.seen = s.pending, !.quietUntil = s.pendingEnd,
                      !.fires[s.pendingEnd] = @ + 1, !.duplicateDetection = @ \/ s.pending = s.seen]

WindowSettleEmpty ==
    /\ s.phase = "submitted"
    /\ s' = [s EXCEPT !.phase = "idle", !.seen = s.pending,
                      !.duplicateDetection = @ \/ s.pending = s.seen]

WindowRestart ==
    /\ ~s.restarted
    /\ s' = [s EXCEPT !.phase = "idle", !.entry = "none", !.restarted = TRUE]

WindowNext == WindowAdvance \/ WindowClaim("scheduled") \/ WindowClaim("manual")
              \/ WindowSkip \/ WindowCheck \/ WindowSubmit \/ WindowFail \/ WindowSettle
              \/ WindowSettleEmpty \/ WindowRestart
WindowSpec == WindowInit /\ [][WindowNext]_vars

WindowAtMostOneFire == \A end \in {2, 4}: s.fires[end] <= 1
WindowClosedHasNoCheck == s.calledAt \subseteq {1, 3}
WindowQuietHasNoCheck == ~s.quietCheck
WindowConsecutiveIdsFireOnce == ~s.duplicateDetection
WindowNextAllowsCheck == (s.now = 3 /\ s.quietUntil <= 2 /\ s.phase = "claimed") => ENABLED WindowCheck

ConditionalHashes == {1, 2}
ConditionalDeadline == 3
ConditionalFailureCap == 3

ConditionalInit ==
    \E once \in BOOLEAN, gated \in BOOLEAN:
        s = [now |-> 0, phase |-> "idle", once |-> once, gated |-> gated,
             consumed |-> FALSE, failures |-> 0, candidate |-> 1, verdict |-> "none",
             confirmed |-> {}, unresolved |-> {}, receipts |-> {}, admittedAt |-> {},
             turns |-> [h \in ConditionalHashes |-> 0],
             openedAt |-> {}, scriptCheckpoint |-> 0]

ConditionalAdvance == s.now < 4 /\ s' = [s EXCEPT !.now = @ + 1]

ConditionalClaim ==
    /\ s.phase = "idle" /\ ~s.consumed
    /\ s' = [s EXCEPT !.verdict = "none",
                      !.phase = IF s.now >= ConditionalDeadline \/ s.failures >= ConditionalFailureCap
                                THEN "skipped" ELSE "checking"]

ConditionalCheckFailed ==
    /\ s.phase = "checking"
    /\ s' = [s EXCEPT !.phase = "skipped", !.failures = @ + 1]

ConditionalDetect ==
    /\ s.phase = "checking"
    /\ \E h \in ConditionalHashes:
        s' = [s EXCEPT !.candidate = h, !.failures = 0,
                      !.phase = IF h \in s.confirmed THEN "skipped" ELSE "gate"]

ConditionalGate ==
    /\ s.phase = "gate"
    /\ \E answer \in (IF s.gated THEN {"yes", "no", "error"} ELSE {"yes"}):
        s' = [s EXCEPT !.verdict = answer,
                      !.phase = IF answer = "yes" THEN "approved" ELSE "skipped"]

ConditionalBlocked ==
    \/ s.consumed \/ s.candidate \in s.confirmed \/ s.candidate \in s.unresolved
    \/ (s.once /\ s.unresolved # {})

ConditionalReserve ==
    /\ s.phase = "approved" /\ s.now < ConditionalDeadline
    /\ s' = [s EXCEPT !.phase = IF ConditionalBlocked THEN "skipped" ELSE "pending"]

ConditionalAdmit ==
    /\ s.phase \in {"pending", "recovering"} /\ s.now < ConditionalDeadline
    /\ s' = [s EXCEPT !.phase = "accepted", !.admittedAt = @ \cup {s.now}]

ConditionalReject ==
    /\ s.phase \in {"pending", "recovering", "accepted"}
    /\ s' = [s EXCEPT !.phase = "skipped"]

ConditionalOpen ==
    /\ s.phase = "accepted" /\ s.now < ConditionalDeadline
    /\ s' = [s EXCEPT !.phase = "fired", !.turns[s.candidate] = @ + 1,
                      !.openedAt = @ \cup {s.now}]

ConditionalConfirm(h, phase) ==
    s' = [s EXCEPT !.phase = phase, !.receipts = @ \cup {h}, !.unresolved = @ \ {h},
                  !.confirmed = @ \cup {h}, !.consumed = s.once]

ConditionalConfirmStart ==
    /\ s.phase = "fired"
    /\ ConditionalConfirm(s.candidate, "opened")

ConditionalCloseUnconfirmed ==
    /\ s.phase \in {"accepted", "fired"}
    /\ s' = [s EXCEPT !.phase = "idle", !.unresolved = @ \cup {s.candidate}]

ConditionalLateCompletion ==
    \E h \in s.unresolved:
        /\ s.turns[h] > 0
        /\ ConditionalConfirm(h, s.phase)

ConditionalExpire ==
    /\ s.phase \in {"approved", "pending", "recovering", "accepted"} /\ s.now >= ConditionalDeadline
    /\ s' = [s EXCEPT !.phase = "skipped"]

ConditionalSettle ==
    /\ s.phase \in {"opened", "skipped"}
    /\ s' = [s EXCEPT !.phase = "idle",
                      !.scriptCheckpoint = IF s.phase = "opened" THEN s.candidate ELSE @]

ConditionalRestart ==
    /\ s.phase \notin {"idle", "recovering", "accepted", "fired"}
    /\ s' = [s EXCEPT !.phase = IF s.phase = "pending" THEN "recovering" ELSE "idle"]
ConditionalPatch == s.scriptCheckpoint # 0 /\ s' = [s EXCEPT !.scriptCheckpoint = 0]

ConditionalNext ==
    ConditionalAdvance \/ ConditionalClaim \/ ConditionalCheckFailed \/ ConditionalDetect
    \/ ConditionalGate \/ ConditionalReserve \/ ConditionalAdmit \/ ConditionalReject \/ ConditionalOpen \/ ConditionalExpire
    \/ ConditionalConfirmStart \/ ConditionalCloseUnconfirmed \/ ConditionalLateCompletion
    \/ ConditionalSettle \/ ConditionalRestart \/ ConditionalPatch

ConditionalSpec == ConditionalInit /\ [][ConditionalNext]_vars

SameHashOpensOnce == \A h \in ConditionalHashes: s.turns[h] <= 1
NoTurnAfterExpiry == \A t \in s.openedAt: t < ConditionalDeadline
OneShotOpensOnce == s.once => s.turns[1] + s.turns[2] <= 1
ConditionalFailuresCapped == s.failures <= ConditionalFailureCap
ConditionalGateAllowsOpen == s.phase \in {"pending", "recovering", "accepted", "fired", "opened"} => s.verdict = "yes"
NoLateAdmission == \A t \in s.admittedAt: t < ConditionalDeadline
ConsumptionRequiresTurn ==
    /\ s.confirmed = s.receipts
    /\ s.confirmed \cap s.unresolved = {}
    /\ s.confirmed = {h \in ConditionalHashes : s.turns[h] > 0}
        \ (s.unresolved \cup (IF s.phase = "fired" THEN {s.candidate} ELSE {}))
    /\ s.consumed = (s.once /\ s.confirmed # {})

=============================================================================
