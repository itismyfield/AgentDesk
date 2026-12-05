---------------------------- MODULE TurnPresenceTyping ----------------------------
EXTENDS Integers, FiniteSets

CONSTANT Fixed

VARIABLES scope, confirmed, native, phase, generation, sampled, sent, refresh
vars == <<scope, confirmed, native, phase, generation, sampled, sent, refresh>>

Observed == confirmed /\ scope \in {"channel", "direct"}
Token == scope # "direct"
SupervisorCanSend == Observed /\ phase = "Busy" /\ (Fixed \/ ~Token)

Init ==
    /\ scope \in {"channel", "direct", "apart", "silent"}
    /\ confirmed \in BOOLEAN
    /\ scope = "direct" => confirmed
    /\ native = (scope \in {"channel", "apart"} /\ ~(Fixed /\ Observed))
    /\ phase = "Busy"
    /\ generation = 1
    /\ sampled = 0
    /\ sent = {}
    /\ refresh = FALSE

Adopt ==
    /\ scope = "channel" /\ ~confirmed
    /\ confirmed' = TRUE
    /\ sent' = {} /\ refresh' = FALSE
    /\ UNCHANGED <<scope, native, phase, generation, sampled>>

PublishIdle ==
    /\ phase = "Busy" /\ generation < 3
    /\ phase' = "Idle" /\ generation' = generation + 1
    /\ sent' = {} /\ refresh' = FALSE
    /\ UNCHANGED <<scope, confirmed, native, sampled>>

PublishBusy ==
    /\ phase = "Idle" /\ generation < 3
    /\ phase' = "Busy" /\ generation' = generation + 1
    /\ sent' = {} /\ refresh' = FALSE
    /\ UNCHANGED <<scope, confirmed, native, sampled>>

Refresh ==
    LET nativeAllowed == native /\ ~(Fixed /\ Observed)
        nativeSend == IF nativeAllowed THEN {<<"native", generation>>} ELSE {}
        presenceSend == IF SupervisorCanSend THEN {<<"supervisor", generation>>} ELSE {}
    IN /\ native' = nativeAllowed
       /\ sent' = nativeSend \cup presenceSend
       /\ refresh' = TRUE
       /\ UNCHANGED <<scope, confirmed, phase, generation, sampled>>

SampleDue ==
    /\ SupervisorCanSend /\ sampled = 0
    /\ sampled' = generation
    /\ sent' = {} /\ refresh' = FALSE
    /\ UNCHANGED <<scope, confirmed, native, phase, generation>>

SendSample ==
    /\ sampled # 0
    /\ sent' = IF SupervisorCanSend /\ sampled = generation
               THEN {<<"supervisor", sampled>>} ELSE {}
    /\ sampled' = 0 /\ refresh' = FALSE
    /\ UNCHANGED <<scope, confirmed, native, phase, generation>>

CompleteNative ==
    /\ native
    /\ native' = FALSE
    /\ sent' = {} /\ refresh' = FALSE
    /\ UNCHANGED <<scope, confirmed, phase, generation, sampled>>

Next == Adopt \/ PublishIdle \/ PublishBusy \/ Refresh \/ SampleDue \/ SendSample \/ CompleteNative

OneSender == Cardinality(sent) <= 1
BusyRefresh == (refresh /\ Observed /\ phase = "Busy") => sent = {<<"supervisor", generation>>}
NoTypingAfterIdle == (Observed /\ phase = "Idle") => sent = {}
CurrentGeneration == \A send \in sent : send[2] = generation
ApartRefresh == (refresh /\ scope = "apart" /\ native) => sent = {<<"native", generation>>}
Silent == scope = "silent" => sent = {}
=================================================================================
