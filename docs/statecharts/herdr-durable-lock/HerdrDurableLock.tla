---- MODULE HerdrDurableLock ----
EXTENDS Integers

CONSTANTS CheckInode, Attempts, LastInode
Participants == {"reader", "writer", "otherWriter"}
Writers == Participants \ {"reader"}
VARIABLES path, fd, phase, remaining

Init ==
    /\ path = 1
    /\ fd = [p \in Participants |-> 0]
    /\ phase = [p \in Participants |-> "Open"]
    /\ remaining = [p \in Participants |-> Attempts]

Open(p) ==
    /\ phase[p] \in {"Open", "Retry"}
    /\ remaining[p] > 0
    /\ fd' = [fd EXCEPT ![p] = path]
    /\ phase' = [phase EXCEPT ![p] = "Waiting"]
    /\ remaining' = [remaining EXCEPT ![p] = @ - 1]
    /\ UNCHANGED path

InSnapshot(p) == phase[p] \in {"Read", "Update"}
Holding(p) == phase[p] \in {"Locked", "Verified", "Read", "Update"}

Lock(p) ==
    /\ phase[p] = "Waiting"
    /\ \A q \in Participants \ {p} :
        (Holding(q) /\ fd[q] = fd[p]) => p = "reader" /\ q = "reader"
    /\ phase' = [phase EXCEPT ![p] = "Locked"]
    /\ UNCHANGED <<path, fd, remaining>>

Verify(p) ==
    /\ phase[p] = "Locked"
    /\ ~CheckInode \/ fd[p] = path
    /\ phase' = [phase EXCEPT ![p] = "Verified"]
    /\ UNCHANGED <<path, fd, remaining>>

Retry(p) ==
    /\ phase[p] = "Locked"
    /\ CheckInode /\ fd[p] # path
    /\ fd' = [fd EXCEPT ![p] = 0]
    /\ phase' = [phase EXCEPT ![p] = IF remaining[p] > 0 THEN "Retry" ELSE "Failed"]
    /\ UNCHANGED <<path, remaining>>

Snapshot(p) ==
    /\ phase[p] = "Verified"
    /\ phase' = [phase EXCEPT ![p] = IF p = "reader" THEN "Read" ELSE "Update"]
    /\ UNCHANGED <<path, fd, remaining>>

Release(p) ==
    /\ InSnapshot(p)
    /\ fd' = [fd EXCEPT ![p] = 0]
    /\ phase' = [phase EXCEPT ![p] = "Done"]
    /\ UNCHANGED <<path, remaining>>

Replace ==
    /\ path < LastInode
    \* Model the waiter race. Replacement respects an already verified owner
    \* of the current sidecar, including during its snapshot access.
    /\ \A p \in Participants :
        fd[p] = path => ~(phase[p] = "Verified" \/ InSnapshot(p))
    /\ path' = path + 1
    /\ UNCHANGED <<fd, phase, remaining>>

Next ==
    Replace \/ \E p \in Participants :
        Open(p) \/ Lock(p) \/ Verify(p) \/ Retry(p) \/ Snapshot(p) \/ Release(p)

CurrentInodeAccess ==
    \A p \in Participants : InSnapshot(p) => fd[p] = path

ExclusiveUpdate ==
    \A p \in Writers :
        (phase[p] = "Update" /\ fd[p] = path) =>
            \A q \in Participants \ {p} : ~InSnapshot(q)

====
