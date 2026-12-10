------------------------------ MODULE AgyAcpRelay ------------------------------
\* The recorded relay owns the provider pipes. AgentDesk only holds a connection.
CONSTANT DiscoverFirst

VARIABLES agentUp, endpoint, connection, row, found, journal, swept, lost

vars == <<agentUp, endpoint, connection, row, found, journal, swept, lost>>

Init ==
    /\ agentUp = TRUE
    /\ endpoint = "none"
    /\ connection = "detached"
    /\ row \in {"own", "other"}
    /\ found = "no"
    /\ journal \in {"same", "other", "unreadable"}
    /\ swept = FALSE
    /\ lost = FALSE

Find ==
    /\ agentUp /\ found = "no"
    /\ found' = CASE journal = "same" -> "yes"
                  [] journal = "unreadable" -> "held"
                  [] OTHER -> "none"
    /\ UNCHANGED <<agentUp, endpoint, connection, row, journal, swept, lost>>

Kept == found \in {"yes", "held"} /\ row = "own"

Reap ==
    /\ agentUp /\ row # "none" /\ ~swept
    /\ found # "no" \/ ~DiscoverFirst
    /\ row' = IF Kept THEN row ELSE "none"
    /\ lost' = (lost \/ (row = "own" /\ journal = "same" /\ ~Kept))
    /\ swept' = TRUE
    /\ UNCHANGED <<agentUp, endpoint, connection, found, journal>>

\* The client may discover a pane endpoint serving either execution.
Discover ==
    /\ agentUp /\ endpoint = "none" /\ found # "no"
    /\ endpoint' \in {"planned", "foreign"}
    /\ UNCHANGED <<agentUp, connection, row, found, journal, swept, lost>>

\* RelayLaunch::attach and State::attach check the execution header.
Attach ==
    /\ agentUp /\ endpoint # "none" /\ connection = "detached"
    /\ connection' = IF endpoint = "planned" THEN "attached" ELSE "held"
    /\ UNCHANGED <<agentUp, endpoint, row, found, journal, swept, lost>>

Crash ==
    /\ agentUp /\ agentUp' = FALSE
    /\ connection' = "detached"
    /\ UNCHANGED <<endpoint, row, found, journal, swept, lost>>

Boot ==
    /\ ~agentUp /\ agentUp' = TRUE
    /\ found' = "no"
    /\ swept' = FALSE
    /\ UNCHANGED <<endpoint, connection, row, journal, lost>>

Next == Find \/ Reap \/ Discover \/ Attach \/ Crash \/ Boot

Spec == Init /\ [][Next]_vars

RelayAttachesOwnExecution == connection = "attached" => endpoint = "planned"
NoOwnRowLost == ~lost
NoOtherRowKept == swept => row # "other"
==============================================================================
