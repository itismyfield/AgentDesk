------------------------------ MODULE AgyAcpRelay ------------------------------
\* The recorded relay owns the provider pipes. AgentDesk only holds a connection.
EXTENDS Naturals

CONSTANTS DiscoverFirst, KeepBeforeReceipt, RestoreSkipsKept

VARIABLE recovery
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

Spec == (Init /\ recovery = 0) /\ [][Next /\ UNCHANGED recovery]_<<vars,recovery>>

RelayAttachesOwnExecution == connection = "attached" => endpoint = "planned"
NoOwnRowLost == ~lost
NoOtherRowKept == swept /\ found # "failed" => row # "other"
NoFailedReceiptOnOwn == ~(marked /\ journal = "same")
NoBootRerun == runs = 1

FirstTurn == <<1, 1, 1>>
NextTurns == {<<1, 1, 2>>, <<1, 2, 2>>}

Written(owner) ==
    /\ recovery' = [current |-> owner, source |-> owner, state |-> "working"]
    /\ IF owner = FirstTurn THEN recovery.current = <<0, 0, 0>>
       ELSE recovery.current = FirstTurn

Publish(source, state, fenced) ==
    /\ source = recovery.current \/ (~fenced /\ source[2] # recovery.current[2])
    /\ recovery' = [recovery EXCEPT !.source = source, !.state = state]

ObserveTurn(fenced) ==
    /\ connection = "attached"
    /\ UNCHANGED vars
    /\ \/ Written(FirstTurn)
       \/ \E owner \in NextTurns : Written(owner)
       \/ /\ recovery.state \in {"working", "permission"}
          /\ \/ Publish(recovery.current, "permission", TRUE)
             \/ Publish(recovery.current, "working", TRUE)
             \/ \E state \in {"done", "idle", "error", "unknown"} :
                    Publish(recovery.current, state, TRUE)
       \/ /\ recovery.current \in NextTurns
          /\ Publish(FirstTurn, "done", fenced)

TurnInit ==
    /\ Init
    /\ recovery = [current |-> <<0, 0, 0>>, source |-> <<0, 0, 0>>, state |-> "unknown"]

TurnNext(fenced) == (Next /\ UNCHANGED recovery) \/ ObserveTurn(fenced)
CurrentRelay == TurnInit /\ [][TurnNext(TRUE)]_<<vars,recovery>>
StaleRelay == TurnInit /\ [][TurnNext(FALSE)]_<<vars,recovery>>
OnlyCurrentTurnVisible == recovery.source = recovery.current

CutoverRelayInit ==
    /\ agentUp = TRUE /\ endpoint = "planned" /\ row = "own"
    /\ connection = "attached" /\ found = "yes" /\ journal = "need"
    /\ swept = FALSE /\ lost = FALSE /\ marked = FALSE /\ recovery = [retry |-> 0, sealed |-> FALSE, receipts |-> 0, state |-> "old"] /\ runs = 0
CutoverAccept ==
    /\ agentUp /\ ~lost /\ connection = "attached" /\ journal = "need"
    /\ journal' = "ackUnknown" /\ runs' = runs + 1
    /\ UNCHANGED <<agentUp, endpoint, connection, row, found, swept, lost, marked>>
CutoverDisconnect ==
    /\ agentUp /\ ~swept /\ connection = "attached"
    /\ agentUp' = FALSE /\ connection' = "detached" /\ swept' = TRUE
    /\ UNCHANGED <<endpoint, row, found, journal, lost, marked, runs>>
CutoverAttach ==
    /\ ~agentUp /\ connection = "detached"
    /\ agentUp' = TRUE /\ connection' = "barrier"
    /\ journal' = IF journal = "ackUnknown" THEN "accepted" ELSE "notAccepted"
    /\ UNCHANGED <<endpoint, row, found, swept, lost, marked, runs>>
CutoverCloseAdmission ==
    /\ ~lost /\ lost' = TRUE
    /\ UNCHANGED <<agentUp, endpoint, connection, row, found, journal, swept, marked, runs>>
RelayMedia ==
    /\ agentUp /\ runs = 1 /\ ~lost
    /\ UNCHANGED <<agentUp, endpoint, connection, row, found, journal, swept, lost, marked, runs>>
    /\ \/ /\ recovery.state \in {"old","fresh"}
          /\ \E result \in {"budget","success","ordinary","clear","effect"} :
               recovery' = [recovery EXCEPT !.state = result]
       \/ /\ recovery.state = "budget" /\ recovery.retry = 0 /\ connection = "attached"
          /\ recovery' = [recovery EXCEPT !.retry = @ + 1, !.state = "fresh"]
       \/ /\ recovery.state \in {"success","budget","ordinary","clear","effect"}
          /\ recovery' = [recovery EXCEPT !.sealed = TRUE, !.state = "sealed"]
       \/ /\ recovery.state = "sealed"
          /\ recovery' = [recovery EXCEPT !.state = "postUnknown"]
       \/ /\ recovery.state = "postUnknown"
          /\ recovery' = [recovery EXCEPT !.state = "confirmed", !.receipts = @ + 1]
RelaySingleRecovery == recovery.retry <= 1 /\ recovery.receipts <= 1 /\ (recovery.receipts = 1 => recovery.sealed) /\ ((recovery.state = "confirmed") = (recovery.receipts = 1))
CutoverRelaySpec ==
    CutoverRelayInit /\ [][ ((CutoverAccept \/ CutoverDisconnect \/ CutoverAttach \/ CutoverCloseAdmission) /\ UNCHANGED recovery) \/ RelayMedia ]_<<vars,recovery>>
CutoverDetachKeepsAndFences ==
    /\ row = "own" /\ endpoint = "planned" /\ ~marked
    /\ runs <= 1
    /\ connection = "barrier" => (journal = "accepted") = (runs = 1)

==============================================================================
