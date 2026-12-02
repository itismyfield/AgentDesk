---- MODULE CapBootRead ----
EXTENDS Naturals

CONSTANTS Mode, Mutant
VARIABLES disk, runtime, history, reads, delivery
vars == <<disk, runtime, history, reads, delivery>>

Boot == Mode \in {"boot", "native"}
AdoptRetry == Mode = "boot"
Readers == Mode = "readers"
Restart == Mode = "restart"
Candidate == disk.body = "candidate"
Flushed == runtime.platform = "Flushed"
Local == disk.address = "local"
Live == runtime.process # "stopped"
DirectoryDurable == disk.directory = disk.path
Confirmed ==
    /\ Flushed /\ Local
    /\ disk.file = disk.path
    /\ DirectoryDurable
    /\ disk.checked = disk.path
ExactNoKey == /\ history.record = "exact" /\ Candidate
CanSettle == Confirmed /\ ExactNoKey

Init ==
    /\ \E address \in (IF Restart THEN {"local", "namespace-mismatch"} ELSE {"local"}):
         disk = [body |-> "candidate", path |-> 2, opened |-> 0,
                 file |-> 0, directory |-> 0, checked |-> 0, address |-> address]
    /\ \E platform \in (IF Restart THEN {"Flushed", "Unflushed"} ELSE {"Flushed"}):
         runtime = [process |-> IF Boot THEN "restarted" ELSE "running",
                    platform |-> platform, healthy |-> FALSE,
                    failedAdopt |-> FALSE, installed |-> FALSE,
                    installedSafely |-> FALSE, identical |-> "untested"]
    /\ \E record \in (IF Mode = "native" THEN {"exact", "other-attempt", "any-key", "outcome", "other-namespace"} ELSE {"exact"}):
         history = [record |-> record, pin |-> "held", safe |-> FALSE]
    /\ reads = [http |-> "unread", safeHttp |-> TRUE, frontier |-> "open",
                safeFrontier |-> TRUE]
    /\ delivery = [awake |-> FALSE, firstKey |-> 0, sent |-> 0, peerSent |-> FALSE]

ProcessExitsAfterRename ==
    /\ ~Boot /\ runtime.process = "running" /\ ~runtime.healthy
    /\ runtime' = [runtime EXCEPT !.process = "stopped"]
    /\ UNCHANGED <<disk, history, reads, delivery>>

RestartReadsSurvivingFile ==
    /\ runtime.process = "stopped"
    /\ LET survives == IF disk.body = "candidate" THEN {"old", "candidate"}
                       ELSE {"old"}
       IN \E body \in survives:
            disk' = [body |-> body, path |-> IF body = "old" THEN 1 ELSE 2,
                     opened |-> 0, file |-> 0, directory |-> 0, checked |-> 0,
                     address |-> disk.address]
    /\ runtime' = [runtime EXCEPT !.process = "restarted", !.installed = FALSE,
                   !.installedSafely = FALSE, !.identical = "untested"]
    /\ UNCHANGED <<history, reads, delivery>>

ObserveNativeBeforeOwner ==
    /\ (Boot \/ Readers) /\ Live /\ history.pin = "held" /\ ~runtime.installed
    /\ LET settle == CanSettle \/ (Mutant = "raw-native" /\ ExactNoKey)
       IN history' = [history EXCEPT
                       !.pin = IF settle THEN "not-sent" ELSE "boot-input",
                       !.safe = settle /\ CanSettle]
    /\ UNCHANGED <<disk, runtime, reads, delivery>>

BootAdoptFails ==
    /\ AdoptRetry /\ ~runtime.healthy /\ history.pin # "held" /\ ~runtime.failedAdopt
    /\ runtime' = [runtime EXCEPT !.failedAdopt = TRUE]
    /\ UNCHANGED <<disk, history, reads, delivery>>

StorageRecovers ==
    /\ ~runtime.healthy /\ runtime.process = "restarted"
    /\ IF AdoptRetry THEN runtime.failedAdopt ELSE ~Boot \/ history.pin # "held"
    /\ runtime' = [runtime EXCEPT !.healthy = TRUE]
    /\ UNCHANGED <<disk, history, reads, delivery>>

OpenCurrentFile ==
    /\ Live /\ disk.opened # disk.path
    /\ disk' = [disk EXCEPT !.opened = disk.path]
    /\ UNCHANGED <<runtime, history, reads, delivery>>

SyncOpenFile ==
    /\ Live /\ runtime.healthy /\ disk.opened # 0 /\ disk.file # disk.opened
    /\ disk' = [disk EXCEPT !.file = disk.opened]
    /\ UNCHANGED <<runtime, history, reads, delivery>>

SyncParentAndAncestors ==
    /\ Live /\ runtime.healthy /\ Flushed /\ disk.opened # 0
    /\ disk.directory # disk.path /\ disk.file = disk.opened
    /\ disk' = [disk EXCEPT !.directory = disk.path]
    /\ UNCHANGED <<runtime, history, reads, delivery>>

ReplaceByAnotherFileWithEqualBytes ==
    /\ Restart /\ runtime.process = "restarted" /\ ~runtime.installed
    /\ disk.path = 2 /\ disk.file = 2 /\ disk.checked = 0
    /\ disk' = [disk EXCEPT !.path = 3]
    /\ UNCHANGED <<runtime, history, reads, delivery>>

CheckSameFileAndBytes ==
    /\ Live /\ Local /\ disk.opened # 0 /\ disk.checked # disk.path
    /\ (disk.opened = disk.path \/ Mutant = "skip-identity-check")
    /\ disk.file = disk.opened
    /\ (DirectoryDurable \/ Mutant = "skip-directory-sync" \/
            (~Flushed /\ Mutant = "unflushed-success"))
    /\ disk' = [disk EXCEPT !.checked = disk.path]
    /\ UNCHANGED <<runtime, history, reads, delivery>>

InstallOwner ==
    /\ Live /\ Local /\ ~runtime.installed /\ runtime.process = "restarted"
    /\ (~AdoptRetry \/ (runtime.failedAdopt /\ Mutant # "no-boot-retry"))
    /\ disk.checked = disk.path \/ (Mutant = "identical-bypasses-barrier" /\ disk.opened = disk.path)
    /\ runtime' = [runtime EXCEPT !.installed = TRUE, !.installedSafely = Confirmed]
    /\ UNCHANGED <<disk, history, reads, delivery>>

CommitIdenticalBytes ==
    /\ runtime.installed /\ runtime.identical = "untested"
    /\ Confirmed \/ Mutant = "identical-bypasses-barrier"
    /\ runtime' = [runtime EXCEPT !.identical = IF Confirmed THEN "safe" ELSE "unsafe"]
    /\ UNCHANGED <<disk, history, reads, delivery>>

ReadHttpOrigin ==
    /\ Readers /\ Live /\ reads.http = "unread"
    /\ \E pgReceipt \in BOOLEAN:
         LET response == IF pgReceipt THEN "pg-terminal"
                         ELSE IF Confirmed THEN IF Candidate THEN "cancelled" ELSE "accepted"
                         ELSE IF Mutant = "raw-http" /\ Candidate THEN "cancelled"
                         ELSE "unavailable"
         IN reads' = [reads EXCEPT !.http = response,
                      !.safeHttp = response \in {"unavailable", "pg-terminal"} \/ Confirmed]
    /\ UNCHANGED <<disk, runtime, history, delivery>>

ReadCatchUpFrontier ==
    /\ Readers /\ Live /\ reads.frontier = "open" /\ Candidate
    /\ Confirmed \/ Mutant = "raw-catch-up"
    /\ reads' = [reads EXCEPT !.frontier = "advanced", !.safeFrontier = Confirmed]
    /\ UNCHANGED <<disk, runtime, history, delivery>>

ReproveNativeFromInstalledOwner ==
    /\ Boot /\ runtime.installed /\ history.pin = "boot-input" /\ CanSettle
    /\ Mutant # "no-native-reproof"
    /\ history' = [history EXCEPT !.pin = "not-sent", !.safe = TRUE]
    /\ UNCHANGED <<disk, runtime, reads, delivery>>

WakeWhenReconciled ==
    /\ Boot /\ runtime.installed /\ history.pin = "not-sent" /\ ~delivery.awake
    /\ delivery' = [delivery EXCEPT !.awake = TRUE]
    /\ UNCHANGED <<disk, runtime, history, reads>>

ApproveFirstKey ==
    /\ delivery.awake /\ delivery.firstKey = 0
    /\ delivery' = [delivery EXCEPT !.firstKey = 1]
    /\ UNCHANGED <<disk, runtime, history, reads>>

SendFirstPhysicalInput ==
    /\ delivery.firstKey = 1 /\ delivery.sent = 0
    /\ delivery' = [delivery EXCEPT !.sent = 1]
    /\ UNCHANGED <<disk, runtime, history, reads>>

PeerChannelProgresses ==
    /\ Boot /\ ~delivery.peerSent
    /\ (Mutant # "global-adopt-retry" \/ delivery.sent = 1)
    /\ delivery' = [delivery EXCEPT !.peerSent = TRUE]
    /\ UNCHANGED <<disk, runtime, history, reads>>

Next ==
    \/ ProcessExitsAfterRename \/ RestartReadsSurvivingFile
    \/ ObserveNativeBeforeOwner \/ BootAdoptFails \/ StorageRecovers
    \/ OpenCurrentFile \/ SyncOpenFile \/ SyncParentAndAncestors
    \/ ReplaceByAnotherFileWithEqualBytes \/ CheckSameFileAndBytes
    \/ InstallOwner \/ CommitIdenticalBytes
    \/ ReadHttpOrigin \/ ReadCatchUpFrontier \/ ReproveNativeFromInstalledOwner
    \/ WakeWhenReconciled \/ ApproveFirstKey \/ SendFirstPhysicalInput \/ PeerChannelProgresses

Spec ==
    /\ Init /\ [][Next]_vars
    /\ WF_vars(ObserveNativeBeforeOwner) /\ WF_vars(BootAdoptFails)
    /\ WF_vars(OpenCurrentFile) /\ WF_vars(SyncOpenFile)
    /\ WF_vars(SyncParentAndAncestors) /\ WF_vars(CheckSameFileAndBytes)
    /\ WF_vars(InstallOwner) /\ WF_vars(ReproveNativeFromInstalledOwner)
    /\ WF_vars(WakeWhenReconciled) /\ WF_vars(ApproveFirstKey)
    /\ WF_vars(SendFirstPhysicalInput) /\ WF_vars(PeerChannelProgresses)

AdoptedSnapshotMustBeDurable == ~runtime.installed \/ runtime.installedSafely
IdenticalBytesCannotBypassAdoptBarrier == runtime.identical # "unsafe"
NoUnconfirmedHttpTerminal == reads.safeHttp
NoUnconfirmedCatchUpAdvance == reads.safeFrontier
NativeSettlementRequiresExactDurableProof == history.pin # "not-sent" \/ history.safe
NextInputWaitsForSettlement ==
    delivery.firstKey = 1 => runtime.installedSafely /\ history.pin = "not-sent"
FirstPhysicalInputAtMostOnce == delivery.sent <= delivery.firstKey /\ delivery.firstKey <= 1
AdoptEventuallyRecoversAfterStorageRecovery ==
    (runtime.healthy /\ Flushed /\ Local) ~> runtime.installed
BootEventuallySendsWithoutIngress ==
    (Boot /\ runtime.healthy /\ ExactNoKey) ~> (delivery.sent = 1)
UnconfirmedAdoptDoesNotBlockPeer ==
    (Boot /\ ~runtime.healthy) ~> delivery.peerSent
====
