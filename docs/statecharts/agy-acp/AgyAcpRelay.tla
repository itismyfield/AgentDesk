------------------------------ MODULE AgyAcpRelay ------------------------------
\* The recorded relay owns the provider pipes. AgentDesk only holds a connection.
VARIABLES agentUp, endpoint, connection

Init ==
    /\ agentUp = TRUE
    /\ endpoint = "none"
    /\ connection = "detached"

\* The client may discover a pane endpoint serving either execution.
Discover ==
    /\ agentUp /\ endpoint = "none"
    /\ endpoint' \in {"planned", "foreign"}
    /\ UNCHANGED <<agentUp, connection>>

\* RelayLaunch::attach and State::attach check the execution header.
Attach ==
    /\ agentUp /\ endpoint # "none" /\ connection = "detached"
    /\ connection' = IF endpoint = "planned" THEN "attached" ELSE "held"
    /\ UNCHANGED <<agentUp, endpoint>>

Crash ==
    /\ agentUp /\ agentUp' = FALSE
    /\ connection' = "detached"
    /\ UNCHANGED endpoint

Boot ==
    /\ ~agentUp /\ agentUp' = TRUE
    /\ UNCHANGED <<endpoint, connection>>

Next == Discover \/ Attach \/ Crash \/ Boot

RelayAttachesOwnExecution == connection = "attached" => endpoint = "planned"
==============================================================================
