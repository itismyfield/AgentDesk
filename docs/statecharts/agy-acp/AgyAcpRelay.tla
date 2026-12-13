------------------------------ MODULE AgyAcpRelay ------------------------------
\* The recorded relay owns the provider pipes. AgentDesk only holds a connection.
EXTENDS Naturals

CONSTANTS DiscoverFirst, KeepBeforeReceipt, RestoreSkipsKept

VARIABLES agentUp, endpoint, connection, row, found, journal, swept, lost, marked, runs

vars == <<agentUp, endpoint, connection, row, found, journal, swept, lost, marked, runs>>

Init ==
    /\ agentUp = TRUE
    /\ endpoint = "none"
    /\ connection = "detached"
    /\ row \in {"own", "other"}
    /\ found = "no"
    /\ journal \in {"same", "other", "unreadable"}
    /\ swept = FALSE
    /\ lost = FALSE
    /\ marked = FALSE
    /\ runs = 1

Header ==
    CASE journal = "same" -> "yes"
      [] journal = "unreadable" -> "held"
      [] OTHER -> "none"

Find ==
    /\ agentUp /\ found = "no"
    /\ found' \in {"failed", Header}
    /\ UNCHANGED <<agentUp, endpoint, connection, row, journal, swept, lost, marked, runs>>

Kept ==
    \/ found \in {"yes", "held"} /\ row = "own"
    \/ found = "failed"

Reap ==
    /\ agentUp /\ row # "none" /\ ~swept
    /\ found # "no" \/ ~DiscoverFirst
    /\ IF row = "own" /\ ~marked /\ (~Kept \/ ~KeepBeforeReceipt)
         THEN /\ marked' = TRUE
              /\ row' = row
              /\ lost' = lost
         ELSE /\ marked' = marked
              /\ row' = IF Kept THEN row ELSE "none"
              /\ lost' = (lost \/ (row = "own" /\ journal = "same" /\ ~Kept))
    /\ swept' = TRUE
    /\ UNCHANGED <<agentUp, endpoint, connection, found, journal, runs>>

Restore ==
    /\ agentUp /\ swept /\ row = "own" /\ ~marked /\ runs = 1
    /\ ~(RestoreSkipsKept /\ Kept)
    /\ runs' = runs + 1
    /\ UNCHANGED <<agentUp, endpoint, connection, row, found, journal, swept, lost, marked>>

\* The client may discover a pane endpoint serving either execution.
Discover ==
    /\ agentUp /\ endpoint = "none" /\ found # "no"
    /\ endpoint' \in {"planned", "foreign"}
    /\ UNCHANGED <<agentUp, connection, row, found, journal, swept, lost, marked, runs>>

\* RelayLaunch::attach and State::attach check the execution header.
Attach ==
    /\ agentUp /\ endpoint # "none" /\ connection = "detached"
    /\ connection' = IF endpoint = "planned" THEN "attached" ELSE "held"
    /\ UNCHANGED <<agentUp, endpoint, row, found, journal, swept, lost, marked, runs>>

Crash ==
    /\ agentUp /\ agentUp' = FALSE
    /\ connection' = "detached"
    /\ UNCHANGED <<endpoint, row, found, journal, swept, lost, marked, runs>>

Boot ==
    /\ ~agentUp /\ agentUp' = TRUE
    /\ found' = "no"
    /\ swept' = FALSE
    /\ UNCHANGED <<endpoint, connection, row, journal, lost, marked, runs>>

Next == Find \/ Reap \/ Restore \/ Discover \/ Attach \/ Crash \/ Boot

Spec == Init /\ [][Next]_vars

RelayAttachesOwnExecution == connection = "attached" => endpoint = "planned"
NoOwnRowLost == ~lost
NoOtherRowKept == swept /\ found # "failed" => row # "other"
NoFailedReceiptOnOwn == ~(marked /\ journal = "same")
NoBootRerun == runs = 1
==============================================================================
