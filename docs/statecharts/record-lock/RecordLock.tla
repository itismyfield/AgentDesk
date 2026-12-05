---- MODULE RecordLock ----
EXTENDS Naturals, FiniteSets

CONSTANTS Callers, MaxAttempts
VARIABLES phase, attempts, inode, observed, current
vars == <<phase, attempts, inode, observed, current>>

Inodes == 1..(Cardinality(Callers) + 1)
Locked == {"locked", "held"}
Terminal == {"closed", "ioError", "exhausted"}
Fresh == CHOOSE id \in Inodes : id \notin {inode[c] : c \in Callers}

Init ==
    /\ phase = [c \in Callers |-> "opening"]
    /\ attempts = [c \in Callers |-> 0]
    /\ inode = [c \in Callers |-> 0]
    /\ observed = [c \in Callers |-> 0]
    /\ current = 1

Open(c) ==
    /\ phase[c] = "opening"
    /\ attempts[c] < MaxAttempts
    /\ current' = IF current = 0 THEN Fresh ELSE current
    /\ inode' = [inode EXCEPT ![c] = current']
    /\ attempts' = [attempts EXCEPT ![c] = @ + 1]
    /\ phase' = [phase EXCEPT ![c] = "opened"]
    /\ UNCHANGED observed

Unlink ==
    /\ current # 0
    /\ current' = 0
    /\ UNCHANGED <<phase, attempts, inode, observed>>

Recreate ==
    /\ current = 0
    /\ current' = Fresh
    /\ UNCHANGED <<phase, attempts, inode, observed>>

Flock(c) ==
    /\ phase[c] = "opened"
    /\ \A peer \in Callers \ {c}: phase[peer] \notin Locked \/ inode[peer] # inode[c]
    /\ phase' = [phase EXCEPT ![c] = "locked"]
    /\ UNCHANGED <<attempts, inode, observed, current>>

Return(c) ==
    /\ phase[c] = "locked"
    /\ inode[c] = current
    /\ phase' = [phase EXCEPT ![c] = "held"]
    /\ observed' = [observed EXCEPT ![c] = current]
    /\ UNCHANGED <<attempts, inode, current>>

Reject(c) ==
    /\ phase[c] = "locked"
    /\ inode[c] # current
    /\ phase' = [phase EXCEPT ![c] = "rejected"]
    /\ inode' = [inode EXCEPT ![c] = 0]
    /\ UNCHANGED <<attempts, observed, current>>

Retry(c) ==
    /\ phase[c] = "rejected"
    /\ attempts[c] < MaxAttempts
    /\ phase' = [phase EXCEPT ![c] = "opening"]
    /\ UNCHANGED <<attempts, inode, observed, current>>

Exhaust(c) ==
    /\ phase[c] = "rejected"
    /\ attempts[c] = MaxAttempts
    /\ phase' = [phase EXCEPT ![c] = "exhausted"]
    /\ UNCHANGED <<attempts, inode, observed, current>>

IoError(c) ==
    /\ phase[c] \in {"opening", "opened", "locked"}
    /\ phase' = [phase EXCEPT ![c] = "ioError"]
    /\ inode' = [inode EXCEPT ![c] = 0]
    /\ UNCHANGED <<attempts, observed, current>>

Drop(c) ==
    /\ phase[c] = "held"
    /\ phase' = [phase EXCEPT ![c] = "closed"]
    /\ inode' = [inode EXCEPT ![c] = 0]
    /\ observed' = [observed EXCEPT ![c] = 0]
    /\ UNCHANGED <<attempts, current>>

Done ==
    /\ \A c \in Callers: phase[c] \in Terminal
    /\ UNCHANGED vars

Next ==
    \/ (\E c \in Callers: phase[c] \notin Terminal) /\ (Unlink \/ Recreate)
    \/ \E c \in Callers:
       \/ Open(c)
       \/ Flock(c)
       \/ Return(c)
       \/ Reject(c)
       \/ Retry(c)
       \/ Exhaust(c)
       \/ IoError(c)
       \/ Drop(c)
    \/ Done

Spec == Init /\ [][Next]_vars /\ (\A c \in Callers: WF_vars(Exhaust(c)))

OneValidGuard ==
    Cardinality({c \in Callers: phase[c] = "held" /\ inode[c] = current}) <= 1

ReturnedCurrent ==
    \A c \in Callers: phase[c] = "held" => inode[c] = observed[c] /\ observed[c] # 0

AttemptBound ==
    \A c \in Callers:
        /\ attempts[c] \in 0..MaxAttempts
        /\ phase[c] = "opening" => attempts[c] < MaxAttempts
        /\ phase[c] = "exhausted" => attempts[c] = MaxAttempts

ExhaustionEndsInError ==
    \A c \in Callers:
        (phase[c] = "rejected" /\ attempts[c] = MaxAttempts) ~> (phase[c] = "exhausted")

====
