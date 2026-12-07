---- MODULE InflightLock ----
EXTENDS Naturals, FiniteSets

CONSTANTS Callers, MaxAttempts
VARIABLES mode, phase, attempts, inode, observed, current, wouldBlock
vars == <<mode, phase, attempts, inode, observed, current, wouldBlock>>

Inodes == 1..(Cardinality(Callers) + 1)
Locked == {"locked", "verified", "held"}
Terminal == {"closed", "contended", "ioError", "exhausted"}
Fresh == CHOOSE id \in Inodes : id \notin {inode[c] : c \in Callers}

Init ==
    /\ mode \in [Callers -> {"blocking", "nonblocking"}]
    /\ phase = [c \in Callers |-> "opening"]
    /\ attempts = [c \in Callers |-> 0]
    /\ inode = [c \in Callers |-> 0]
    /\ observed = [c \in Callers |-> 0]
    /\ current = 1
    /\ wouldBlock = {}

Busy(c) ==
    \E peer \in Callers \ {c}: phase[peer] \in Locked /\ inode[peer] = inode[c]

Open(c) ==
    /\ phase[c] = "opening"
    /\ attempts[c] < MaxAttempts
    /\ current' = IF current = 0 THEN Fresh ELSE current
    /\ inode' = [inode EXCEPT ![c] = current']
    /\ attempts' = [attempts EXCEPT ![c] = @ + 1]
    /\ phase' = [phase EXCEPT ![c] = "opened"]
    /\ UNCHANGED <<mode, observed, wouldBlock>>

Unlink ==
    /\ current # 0
    /\ current' = 0
    /\ UNCHANGED <<mode, phase, attempts, inode, observed, wouldBlock>>

Recreate ==
    /\ current = 0
    /\ current' = Fresh
    /\ UNCHANGED <<mode, phase, attempts, inode, observed, wouldBlock>>

WaitForLock(c) ==
    /\ phase[c] = "opened"
    /\ mode[c] = "blocking"
    /\ Busy(c)
    /\ phase' = [phase EXCEPT ![c] = "waiting"]
    /\ UNCHANGED <<mode, attempts, inode, observed, current, wouldBlock>>

TryLock(c) ==
    /\ phase[c] = "opened"
    /\ mode[c] = "nonblocking"
    /\ IF Busy(c)
       THEN /\ wouldBlock' = wouldBlock \cup {c}
            /\ phase' = [phase EXCEPT ![c] = "contended"]
            /\ inode' = [inode EXCEPT ![c] = 0]
       ELSE /\ UNCHANGED <<wouldBlock, inode>>
            /\ phase' = [phase EXCEPT ![c] = "locked"]
    /\ UNCHANGED <<mode, attempts, observed, current>>

BlockingLock(c) ==
    /\ phase[c] \in {"opened", "waiting"}
    /\ mode[c] = "blocking"
    /\ ~Busy(c)
    /\ phase' = [phase EXCEPT ![c] = "locked"]
    /\ UNCHANGED <<mode, attempts, inode, observed, current, wouldBlock>>

Verify(c) ==
    /\ phase[c] = "locked"
    /\ inode[c] = current
    /\ observed' = [observed EXCEPT ![c] = current]
    /\ phase' = [phase EXCEPT ![c] = "verified"]
    /\ UNCHANGED <<mode, attempts, inode, current, wouldBlock>>

Return(c) ==
    /\ phase[c] = "verified"
    /\ phase' = [phase EXCEPT ![c] = "held"]
    /\ UNCHANGED <<mode, attempts, inode, observed, current, wouldBlock>>

Reject(c) ==
    /\ phase[c] = "locked"
    /\ inode[c] # current
    /\ phase' = [phase EXCEPT ![c] = "rejected"]
    /\ inode' = [inode EXCEPT ![c] = 0]
    /\ UNCHANGED <<mode, attempts, observed, current, wouldBlock>>

Retry(c) ==
    /\ phase[c] = "rejected"
    /\ attempts[c] < MaxAttempts
    /\ phase' = [phase EXCEPT ![c] = "opening"]
    /\ UNCHANGED <<mode, attempts, inode, observed, current, wouldBlock>>

Exhaust(c) ==
    /\ phase[c] = "rejected"
    /\ attempts[c] = MaxAttempts
    /\ phase' = [phase EXCEPT ![c] = "exhausted"]
    /\ UNCHANGED <<mode, attempts, inode, observed, current, wouldBlock>>

IoError(c) ==
    /\ phase[c] \in {"opening", "opened", "waiting", "locked"}
    /\ ~(phase[c] = "opened" /\ mode[c] = "nonblocking" /\ Busy(c))
    /\ phase' = [phase EXCEPT ![c] = "ioError"]
    /\ inode' = [inode EXCEPT ![c] = 0]
    /\ UNCHANGED <<mode, attempts, observed, current, wouldBlock>>

Drop(c) ==
    /\ phase[c] = "held"
    /\ phase' = [phase EXCEPT ![c] = "closed"]
    /\ inode' = [inode EXCEPT ![c] = 0]
    /\ observed' = [observed EXCEPT ![c] = 0]
    /\ UNCHANGED <<mode, attempts, current, wouldBlock>>

Done ==
    /\ \A c \in Callers: phase[c] \in Terminal
    /\ UNCHANGED vars

Next ==
    \/ (\E c \in Callers: phase[c] \notin Terminal) /\ (Unlink \/ Recreate)
    \/ \E c \in Callers:
       \/ Open(c)
       \/ WaitForLock(c)
       \/ TryLock(c)
       \/ BlockingLock(c)
       \/ Verify(c)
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

ReturnedVerifiedFile ==
    \A c \in Callers: phase[c] = "held" => inode[c] = observed[c] /\ observed[c] # 0

NonblockingNeverWaits ==
    \A c \in Callers: phase[c] = "waiting" => mode[c] = "blocking"

ImmediateTryContention ==
    \A c \in wouldBlock: phase[c] = "contended" /\ inode[c] = 0

AttemptBound ==
    \A c \in Callers:
        /\ attempts[c] \in 0..MaxAttempts
        /\ phase[c] = "opening" => attempts[c] < MaxAttempts
        /\ phase[c] = "exhausted" => attempts[c] = MaxAttempts

ExhaustionEndsInError ==
    \A c \in Callers:
        (phase[c] = "rejected" /\ attempts[c] = MaxAttempts) ~> (phase[c] = "exhausted")

====
