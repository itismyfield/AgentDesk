---- MODULE CapClearRecovery ----
EXTENDS Naturals, FiniteSets

CONSTANTS Mode, Mutant
VARIABLES queue, command, plan, marker, effects
vars == <<queue, command, plan, marker, effects>>

FormatMode == Mode = "format"
ResultMode == Mode = "result"
LifetimeMode == Mode = "lifetime"
Protected == 3
InitialIds == {1, 2, Protected, 99}
Legacy == {"array", "v1", "absent"}
DiscordTail(ids) == CHOOSE id \in ((ids \ {99}) \cup {0}):
    \A other \in ids \ {99}: other <= id
Invalid == {"read-error", "bad-json", "bad-v1", "future", "unknown", "wrong-namespace"}
ValidV2 == queue.format = "v2" /\ queue.platform = "Flushed"
UsesMarker == plan.marker # "unknown"
NeedsDiskWork == UsesMarker \/ plan.cursor # 0
Unfinished == command.phase \in {"pending", "durable", "ack-pending", "stopped"}
MatchOnDisk == queue.body = "candidate" /\ plan.fingerprint = queue.items
Confirmed == queue.body = "candidate" /\ queue.synced
NoDiskWork == queue.intent = "absent" /\ ~NeedsDiskWork
DoneMarker == ~UsesMarker \/ effects.marker = "confirmed" \/ marker.file = "successor"
DoneCursors == effects.cursor >= plan.cursor /\ effects.scan >= plan.cursor
DurableAck == DoneMarker /\ DoneCursors

Init ==
    /\ \E format \in (IF FormatMode THEN Legacy \cup Invalid \cup {"v2"} ELSE {"v2"}),
          platform \in (IF FormatMode THEN {"Flushed", "Unflushed"} ELSE {"Flushed"}):
         queue = [format |-> format, platform |-> platform, body |-> "old",
                  items |-> IF format = "absent" THEN {} ELSE InitialIds,
                  synced |-> TRUE, writable |-> TRUE, intent |-> "absent"]
    /\ \E explicit \in (IF LifetimeMode THEN BOOLEAN ELSE {FALSE}):
         command = [phase |-> "new", caller |-> TRUE, scratch |-> LifetimeMode,
                    explicit |-> explicit, crashed |-> FALSE, reported |-> FALSE,
                    result |-> {}, count |-> 0, unknown |-> FALSE,
                    memoryFinalized |-> FALSE, rolledBack |-> FALSE]
    /\ plan = [registry |-> FALSE, initial |-> {}, removed |-> {}, fingerprint |-> {},
               byDispatch |-> {}, marker |-> "unknown", cursor |-> 0]
    /\ \E original \in (IF LifetimeMode THEN {"original", "unknown", "absent"} ELSE {"original"}):
         marker = [file |-> original, flushed |-> TRUE, fail |-> FALSE]
    /\ effects = [remint |-> 0, marker |-> "untrusted", cursor |-> 0, scan |-> 0,
                  grant |-> 1, revokedSuccessor |-> FALSE, successorMarkerLost |-> FALSE,
                  admitted |-> FALSE, admittedEarly |-> FALSE, readoptBypassed |-> FALSE,
                  replayedDiscarded |-> FALSE, legacyWrites |-> 0]

FailUnknownFormat ==
    /\ command.phase = "new" /\ ~ValidV2 /\ queue.format \notin Legacy
    /\ Mutant # "unknown-legacy-fallback"
    /\ ~(queue.format = "v2" /\ Mutant = "unflushed-clear")
    /\ command' = [command EXCEPT !.phase = "failed", !.unknown = TRUE]
    /\ UNCHANGED <<queue, plan, marker, effects>>

ClearLegacy ==
    /\ FormatMode /\ command.phase = "new"
    /\ queue.format \in Legacy \/ (Mutant = "unknown-legacy-fallback" /\ queue.format \in Invalid)
    /\ queue' = [queue EXCEPT !.items = {}]
    /\ command' = [command EXCEPT !.phase = "finished"]
    /\ effects' = [effects EXCEPT !.legacyWrites = 1]
    /\ UNCHANGED <<plan, marker>>

CaptureOriginalClearPlan ==
    /\ command.phase = "new"
    /\ ValidV2 \/ (queue.format = "v2" /\ Mutant = "unflushed-clear")
    /\ LET removed == queue.items \ {Protected}
           pretty == queue.items \ removed
       IN plan' = [registry |-> TRUE, initial |-> queue.items, removed |-> removed,
                   fingerprint |-> IF Mutant = "unnormalized-fingerprint" THEN pretty \cup {99} ELSE pretty,
                   byDispatch |-> IF ResultMode THEN {2, 4} ELSE {},
                   marker |-> IF marker.file = "original" THEN "original" ELSE "unknown",
                   cursor |-> IF command.explicit THEN DiscordTail(removed) ELSE 0]
    /\ command' = [command EXCEPT !.phase = "planned"]
    /\ UNCHANGED <<queue, marker, effects>>

AppendBeforeFirstPublish ==
    /\ ResultMode /\ command.phase = "planned" /\ 4 \notin queue.items
    /\ queue' = [queue EXCEPT !.items = @ \cup {4}]
    /\ UNCHANGED <<command, plan, marker, effects>>

ReadoptStaleBaseWithoutPending ==
    /\ command.phase = "planned" /\ queue.synced /\ plan.initial # queue.items
    /\ command' = [command EXCEPT !.phase = "new"]
    /\ UNCHANGED <<queue, plan, marker, effects>>

PublishClearCandidate ==
    /\ command.phase = "planned" /\ plan.initial = queue.items
    /\ queue' = [queue EXCEPT !.body = "candidate", !.items = @ \ plan.removed,
                  !.intent = IF NeedsDiskWork THEN "clear" ELSE "absent",
                  !.synced = FALSE, !.writable = FALSE]
    /\ command' = [command EXCEPT !.phase = "pending"]
    /\ UNCHANGED <<plan, marker, effects>>

StorageBecomesWritable ==
    /\ command.phase = "pending" /\ ~queue.writable
    /\ queue' = [queue EXCEPT !.writable = TRUE]
    /\ UNCHANGED <<command, plan, marker, effects>>

ConfirmOldDuringLiveRecovery ==
    /\ command.phase = "pending" /\ ~command.crashed /\ ~command.rolledBack
    /\ queue' = [queue EXCEPT !.body = "old", !.items = plan.initial,
                  !.intent = "absent", !.synced = TRUE, !.writable = TRUE]
    /\ command' = [command EXCEPT !.rolledBack = TRUE,
                   !.phase = IF command.caller THEN "new" ELSE "failed"]
    /\ UNCHANGED <<plan, marker, effects>>

ReturnFailureWhilePending ==
    /\ ~ResultMode /\ command.phase = "pending" /\ command.caller
    /\ command' = [command EXCEPT !.caller = FALSE, !.unknown = TRUE]
    /\ UNCHANGED <<queue, plan, marker, effects>>

DisposeScratchWithoutMailbox ==
    /\ LifetimeMode /\ command.phase = "pending" /\ command.scratch /\ ~command.caller
    /\ command' = [command EXCEPT !.scratch = FALSE]
    /\ plan' = [plan EXCEPT !.registry = Mutant # "drop-scratch-plan"]
    /\ UNCHANGED <<queue, marker, effects>>

SkipPendingWithNewActor ==
    /\ command.phase = "pending" /\ ~queue.synced /\ Mutant = "readopt-pending"
    /\ effects' = [effects EXCEPT !.readoptBypassed = TRUE]
    /\ UNCHANGED <<queue, command, plan, marker>>

CrashProcess ==
    /\ LifetimeMode /\ ~command.crashed /\ command.phase \in {"pending", "durable", "ack-pending"}
    /\ command' = [command EXCEPT !.crashed = TRUE, !.caller = FALSE,
                   !.scratch = FALSE, !.memoryFinalized = FALSE, !.phase = "stopped"]
    /\ plan' = [plan EXCEPT !.registry = FALSE]
    /\ UNCHANGED <<queue, marker, effects>>

RestartWithOldSnapshot ==
    /\ command.phase = "stopped" /\ effects.remint = 0 /\ ~queue.synced
    /\ queue' = [queue EXCEPT !.body = "old", !.items = plan.initial,
                  !.intent = "absent", !.synced = TRUE]
    /\ command' = [command EXCEPT !.phase = "failed"]
    /\ UNCHANGED <<plan, marker, effects>>

RestartWithCandidate ==
    /\ command.phase = "stopped"
    /\ LET saved == IF Mutant = "drop-restart-intent" THEN "absent" ELSE queue.intent
       IN /\ queue' = [queue EXCEPT !.intent = saved, !.synced = FALSE]
          /\ command' = [command EXCEPT !.phase = IF saved = "clear" THEN "pending" ELSE "finished"]
    /\ UNCHANGED <<plan, marker, effects>>

ConfirmOriginalCandidate ==
    /\ command.phase = "pending" /\ MatchOnDisk /\ queue.writable
    /\ (plan.registry \/ (command.crashed /\ queue.intent = "clear"))
    /\ ValidV2 \/ Mutant = "unflushed-clear"
    /\ queue' = [queue EXCEPT !.synced = ValidV2]
    /\ command' = [command EXCEPT !.phase = "durable"]
    /\ UNCHANGED <<plan, marker, effects>>

InstallSuccessorGrant ==
    /\ LifetimeMode /\ command.phase \in {"pending", "durable"} /\ effects.grant = 1
    /\ effects' = [effects EXCEPT !.grant = 2]
    /\ UNCHANGED <<queue, command, plan, marker>>

ReplaceMarker ==
    /\ LifetimeMode /\ command.phase \in {"pending", "durable"}
    /\ marker.file \in {"original", "absent"}
    /\ marker' = [marker EXCEPT !.file = "successor", !.flushed = TRUE]
    /\ UNCHANGED <<queue, command, plan, effects>>

FinalizeOriginalClearInMemory ==
    /\ command.phase = "durable" /\ ~command.memoryFinalized
    /\ command' = [command EXCEPT !.memoryFinalized = TRUE]
    /\ effects' = IF ~plan.registry THEN effects
                  ELSE [effects EXCEPT !.remint = @ + 1,
                        !.revokedSuccessor = @ \/ (effects.grant = 2 /\ Mutant = "revoke-new-grant"),
                        !.grant = IF effects.grant = 1 \/ Mutant = "revoke-new-grant" THEN 0 ELSE @]
    /\ UNCHANGED <<queue, plan, marker>>

UnlinkOnlyOriginalMarker ==
    /\ command.phase = "durable" /\ command.memoryFinalized /\ UsesMarker
    /\ marker.file = "original" \/ (marker.file = "successor" /\ Mutant = "unlink-replacement-marker")
    /\ marker' = [marker EXCEPT !.file = "absent", !.flushed = FALSE]
    /\ effects' = [effects EXCEPT !.successorMarkerLost = @ \/ marker.file = "successor"]
    /\ UNCHANGED <<queue, command, plan>>

MarkerDirectoryFlushFails ==
    /\ command.phase = "durable" /\ marker.file = "absent" /\ ~marker.flushed /\ ~marker.fail
    /\ marker' = [marker EXCEPT !.fail = TRUE]
    /\ UNCHANGED <<queue, command, plan, effects>>

ConfirmAbsentMarkerAfterParentSync ==
    /\ command.phase = "durable" /\ UsesMarker /\ marker.file = "absent"
    /\ effects.marker = "untrusted"
    /\ marker' = [marker EXCEPT !.flushed = ~(marker.fail /\ Mutant = "enoent-is-durable")]
    /\ effects' = [effects EXCEPT !.marker = "confirmed"]
    /\ UNCHANGED <<queue, command, plan>>

WriteCatchUpCursor ==
    /\ command.phase = "durable" /\ command.memoryFinalized /\ DoneMarker
    /\ effects.cursor < plan.cursor
    /\ effects' = [effects EXCEPT !.cursor = plan.cursor]
    /\ UNCHANGED <<queue, command, plan, marker>>

WriteScanProgress ==
    /\ command.phase = "durable" /\ command.memoryFinalized /\ DoneMarker
    /\ effects.scan < plan.cursor
    /\ effects' = [effects EXCEPT !.scan = plan.cursor]
    /\ UNCHANGED <<queue, command, plan, marker>>

PublishPostprocessingAck ==
    /\ command.phase = "durable" /\ command.memoryFinalized /\ DurableAck
    /\ queue' = [queue EXCEPT !.intent = IF NoDiskWork THEN "absent" ELSE "ack"]
    /\ command' = [command EXCEPT !.phase = "ack-pending"]
    /\ UNCHANGED <<plan, marker, effects>>

ConfirmAckAndReturnExactResult ==
    /\ command.phase = "ack-pending"
    /\ LET original == plan.removed \cup plan.byDispatch
           result == CASE Mutant = "drop-original-ids" -> {}
                       [] Mutant = "recompute-clear" -> queue.items \ {Protected}
                       [] OTHER -> original
       IN command' = [command EXCEPT !.phase = "finished", !.reported = command.caller,
                      !.result = IF command.caller THEN result ELSE {},
                      !.count = IF ~command.caller THEN 0
                                ELSE IF Mutant = "double-count-ids" THEN
                                    Cardinality(plan.removed) + Cardinality(plan.byDispatch)
                                ELSE Cardinality(result)]
    /\ queue' = [queue EXCEPT !.intent = "absent"]
    /\ UNCHANGED <<plan, marker, effects>>

AdmitFollowingInput ==
    /\ LifetimeMode /\ ~effects.admitted
    /\ command.phase \in {"finished", "failed"} \/ (Mutant = "admit-before-finalize" /\ Unfinished)
    /\ effects' = [effects EXCEPT !.admitted = TRUE, !.admittedEarly = Unfinished]
    /\ UNCHANGED <<queue, command, plan, marker>>

ResumeBootCatchUp ==
    /\ LifetimeMode /\ command.crashed /\ command.explicit /\ ~effects.replayedDiscarded
    /\ queue.body = "candidate" /\ ~DoneCursors
    /\ command.phase = "finished" \/ (Mutant = "replay-before-effects" /\ command.phase = "pending")
    /\ effects' = [effects EXCEPT !.replayedDiscarded = TRUE]
    /\ UNCHANGED <<queue, command, plan, marker>>

Next ==
    \/ FailUnknownFormat \/ ClearLegacy \/ CaptureOriginalClearPlan
    \/ AppendBeforeFirstPublish \/ ReadoptStaleBaseWithoutPending \/ PublishClearCandidate
    \/ StorageBecomesWritable \/ ConfirmOldDuringLiveRecovery
    \/ ReturnFailureWhilePending \/ DisposeScratchWithoutMailbox \/ SkipPendingWithNewActor
    \/ CrashProcess \/ RestartWithOldSnapshot \/ RestartWithCandidate \/ ConfirmOriginalCandidate
    \/ InstallSuccessorGrant \/ ReplaceMarker \/ FinalizeOriginalClearInMemory
    \/ UnlinkOnlyOriginalMarker \/ MarkerDirectoryFlushFails \/ ConfirmAbsentMarkerAfterParentSync
    \/ WriteCatchUpCursor \/ WriteScanProgress \/ PublishPostprocessingAck
    \/ ConfirmAckAndReturnExactResult \/ AdmitFollowingInput \/ ResumeBootCatchUp

Spec ==
    /\ Init /\ [][Next]_vars
    /\ WF_vars(CaptureOriginalClearPlan) /\ WF_vars(ReadoptStaleBaseWithoutPending)
    /\ WF_vars(PublishClearCandidate) /\ WF_vars(StorageBecomesWritable)
    /\ WF_vars(ConfirmOriginalCandidate) /\ WF_vars(FinalizeOriginalClearInMemory)
    /\ WF_vars(UnlinkOnlyOriginalMarker) /\ WF_vars(ConfirmAbsentMarkerAfterParentSync)
    /\ WF_vars(WriteCatchUpCursor) /\ WF_vars(WriteScanProgress)
    /\ WF_vars(PublishPostprocessingAck) /\ WF_vars(ConfirmAckAndReturnExactResult)
    /\ WF_vars(RestartWithOldSnapshot \/ RestartWithCandidate)

UnknownFormatNeverReachesLegacy ==
    queue.format \in Invalid => queue.items = InitialIds /\ effects.legacyWrites = 0 /\ marker.file = "original"
UnsupportedClearPreservesFiles ==
    queue.format = "v2" /\ queue.platform = "Unflushed" =>
        queue.items = InitialIds /\ marker.file = "original" /\ ~command.reported
PendingOwnerCannotBeBypassed == ~effects.readoptBypassed
PendingPlanOutlivesScratch ==
    LifetimeMode /\ command.phase = "pending" /\ ~command.crashed => plan.registry
NoClearEffectsBeforeDurableCommit ==
    (effects.remint > 0 \/ effects.marker = "confirmed" \/ effects.cursor > 0 \/ effects.scan > 0)
      => queue.body = "candidate"
         /\ (queue.synced \/ (command.crashed /\ command.phase \in {"stopped", "pending", "finished"}))
MarkerTrustRequiresDurableAbsence ==
    effects.marker = "confirmed" => marker.flushed
ClearFinalizationIsExact ==
    /\ ~effects.revokedSuccessor /\ ~effects.successorMarkerLost
    /\ (queue.body = "candidate" => Protected \in queue.items)
RestartDoesNotInventCommandSuccess == command.reported => command.caller
RecoveredClearReturnsOriginalResult ==
    command.reported => command.result = plan.removed \cup plan.byDispatch
DeduplicateReportedIds ==
    command.reported => command.count = Cardinality(command.result)
ExplicitCheckpointExcludesSyntheticIds ==
    plan.cursor = 0 \/ (command.explicit /\ plan.cursor = DiscordTail(plan.removed))
ClearRemintRunsAtMostOnce == effects.remint <= 1
CandidateFingerprintMatchesPublishedBytes == queue.body = "candidate" => MatchOnDisk
NextAdmissionWaitsForClear == ~effects.admittedEarly
FinishClearBeforeBootCatchUp == ~effects.replayedDiscarded
DurableEffectsNotLostOnRestart ==
    command.crashed /\ queue.body = "candidate" /\ command.phase = "finished" => DurableAck
RecoveredClearFinishesOriginalCommand ==
    (command.phase = "pending" /\ command.caller) ~> command.reported
ClearFinishesWithoutOriginalCaller ==
    (LifetimeMode /\ command.phase = "pending" /\ ~command.caller)
      ~> (command.phase \in {"finished", "failed"})
====
