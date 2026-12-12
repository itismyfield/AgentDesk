---- MODULE HerdrDurableLock ----
EXTENDS Integers

CONSTANTS CheckInode, ReapLock, Attempts, LastInode
Participants == {"reader", "writer", "otherWriter"}
Writers == Participants \ {"reader"}
VARIABLES path, fd, phase, remaining, snapshot, pending, rfd, rphase, lost

vars == <<path, fd, phase, remaining, snapshot, pending, rfd, rphase, lost>>
records == <<snapshot, pending>>
reaper == <<rfd, rphase, lost>>

Init ==
    /\ path = 1
    /\ fd = [p \in Participants |-> 0]
    /\ phase = [p \in Participants |-> "Open"]
    /\ remaining = [p \in Participants |-> Attempts]
    /\ snapshot = FALSE
    /\ pending = FALSE
    /\ rfd = 0
    /\ rphase = "Idle"
    /\ lost = FALSE

ReaperHolds(i) == ReapLock /\ rphase \in {"Locked", "Checked"} /\ rfd = i

Open(p) ==
    /\ phase[p] \in {"Open", "Retry"}
    /\ remaining[p] > 0
    /\ fd' = [fd EXCEPT ![p] = path]
    /\ phase' = [phase EXCEPT ![p] = "Waiting"]
    /\ remaining' = [remaining EXCEPT ![p] = @ - 1]
    /\ UNCHANGED <<path, records, reaper>>

InSnapshot(p) == phase[p] \in {"Read", "Update"}
Holding(p) == phase[p] \in {"Locked", "Verified", "Read", "Update"}

Lock(p) ==
    /\ phase[p] = "Waiting"
    /\ \A q \in Participants \ {p} :
        (Holding(q) /\ fd[q] = fd[p]) => p = "reader" /\ q = "reader"
    /\ ~ReaperHolds(fd[p])
    /\ phase' = [phase EXCEPT ![p] = "Locked"]
    /\ UNCHANGED <<path, fd, remaining, records, reaper>>

Verify(p) ==
    /\ phase[p] = "Locked"
    /\ ~CheckInode \/ fd[p] = path
    /\ phase' = [phase EXCEPT ![p] = "Verified"]
    /\ UNCHANGED <<path, fd, remaining, records, reaper>>

Retry(p) ==
    /\ phase[p] = "Locked"
    /\ CheckInode /\ fd[p] # path
    /\ fd' = [fd EXCEPT ![p] = 0]
    /\ phase' = [phase EXCEPT ![p] = IF remaining[p] > 0 THEN "Retry" ELSE "Failed"]
    /\ UNCHANGED <<path, remaining, records, reaper>>

Snapshot(p) ==
    /\ phase[p] = "Verified"
    /\ phase' = [phase EXCEPT ![p] = IF p = "reader" THEN "Read" ELSE "Update"]
    /\ pending' = (pending \/ p # "reader")
    /\ UNCHANGED <<path, fd, remaining, snapshot, reaper>>

Release(p) ==
    /\ InSnapshot(p)
    /\ fd' = [fd EXCEPT ![p] = 0]
    /\ phase' = [phase EXCEPT ![p] = "Done"]
    /\ snapshot' = (snapshot \/ p # "reader")
    /\ pending' = (pending /\ p = "reader")
    /\ UNCHANGED <<path, remaining, reaper>>

Replace ==
    /\ path < LastInode
    \* Model the waiter race. Replacement respects an already verified owner
    \* of the current sidecar, including during its snapshot access.
    /\ \A p \in Participants :
        fd[p] = path => ~(phase[p] = "Verified" \/ InSnapshot(p))
    /\ ~ReaperHolds(path)
    /\ path' = path + 1
    /\ UNCHANGED <<fd, phase, remaining, records, reaper>>

ReapOpen ==
    /\ rphase = "Idle"
    /\ rfd' = path
    /\ rphase' = "Opened"
    /\ UNCHANGED <<path, fd, phase, remaining, records, lost>>

ReapTryLock ==
    /\ rphase = "Opened"
    /\ rphase' =
        IF ReapLock /\ \E p \in Participants : Holding(p) /\ fd[p] = rfd
        THEN "Done" ELSE "Locked"
    /\ UNCHANGED <<path, fd, phase, remaining, records, rfd, lost>>

ReapCheck ==
    /\ rphase = "Locked"
    /\ rphase' = IF rfd = path /\ ~snapshot /\ ~pending THEN "Checked" ELSE "Done"
    /\ UNCHANGED <<path, fd, phase, remaining, records, rfd, lost>>

ReapUnlink ==
    /\ rphase = "Checked"
    /\ path < LastInode
    /\ path' = path + 1
    /\ lost' = (snapshot \/ pending)
    /\ rfd' = 0
    /\ rphase' = "Done"
    /\ UNCHANGED <<fd, phase, remaining, records>>

Next ==
    Replace \/ ReapOpen \/ ReapTryLock \/ ReapCheck \/ ReapUnlink \/ \E p \in Participants :
        Open(p) \/ Lock(p) \/ Verify(p) \/ Retry(p) \/ Snapshot(p) \/ Release(p)

CurrentInodeAccess ==
    \A p \in Participants : InSnapshot(p) => fd[p] = path

ExclusiveUpdate ==
    \A p \in Writers :
        (phase[p] = "Update" /\ fd[p] = path) =>
            \A q \in Participants \ {p} : ~InSnapshot(q)

RecordedSidecarKept == ~lost

====
