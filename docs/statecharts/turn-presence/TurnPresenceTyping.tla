---------------------------- MODULE TurnPresenceTyping ----------------------------
EXTENDS Integers, FiniteSets

CONSTANT Fixed

VARIABLES scope, confirmed, native, phase, generation, sampled, sent, refresh
vars == <<scope, confirmed, native, phase, generation, sampled, sent, refresh>>

Observed == confirmed /\ scope \in {"channel", "direct"}
Token == scope # "direct"
SupervisorCanSend == Observed /\ phase = "Busy" /\ (Fixed \/ ~Token)

Init ==
    /\ scope \in {"channel", "direct", "apart", "recorded", "silent"}
    /\ confirmed \in BOOLEAN
    /\ scope = "direct" => confirmed
    /\ native = (scope \in {"channel", "apart", "recorded"} /\ ~(Fixed /\ Observed))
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
    /\ scope # "recorded"
    /\ phase = "Busy" /\ generation < 3
    /\ phase' = "Idle" /\ generation' = generation + 1
    /\ sent' = {} /\ refresh' = FALSE
    /\ UNCHANGED <<scope, confirmed, native, sampled>>

PublishBusy ==
    /\ phase = "Idle" /\ generation < 3
    /\ phase' = "Busy" /\ generation' = generation + 1
    /\ native' = IF scope = "recorded" THEN TRUE ELSE native
    /\ sent' = {} /\ refresh' = FALSE
    /\ UNCHANGED <<scope, confirmed, sampled>>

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

CompleteRecorded(episode) ==
    /\ scope = "recorded"
    /\ phase' = IF episode = generation THEN "Idle" ELSE phase
    /\ native' = IF Fixed /\ episode = generation THEN FALSE ELSE native
    /\ sent' = {} /\ refresh' = FALSE
    /\ UNCHANGED <<scope, confirmed, generation, sampled>>

CompleteNative ==
    /\ scope # "recorded"
    /\ native
    /\ native' = FALSE
    /\ sent' = {} /\ refresh' = FALSE
    /\ UNCHANGED <<scope, confirmed, phase, generation, sampled>>

Next == Adopt \/ PublishIdle \/ PublishBusy \/ Refresh \/ SampleDue \/ SendSample \/ CompleteNative
        \/ (\E episode \in 1..generation : CompleteRecorded(episode))

OneSender == Cardinality(sent) <= 1
BusyRefresh == (refresh /\ Observed /\ phase = "Busy") => sent = {<<"supervisor", generation>>}
RecordedBusyRefresh == (refresh /\ scope = "recorded" /\ phase = "Busy") => sent = {<<"native", generation>>}
NoTypingAfterIdle == ((Observed \/ scope = "recorded") /\ phase = "Idle") => sent = {}
CurrentGeneration == \A send \in sent : send[2] = generation
ApartRefresh == (refresh /\ scope = "apart" /\ native) => sent = {<<"native", generation>>}
Silent == scope = "silent" => sent = {}
=================================================================================
