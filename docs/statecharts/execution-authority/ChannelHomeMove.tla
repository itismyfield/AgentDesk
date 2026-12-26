---- MODULE ChannelHomeMove ----
EXTENDS Naturals, FiniteSets

CONSTANT FenceOld

Hosts == {"herdr", "herdr_core", "rex"}
Nodes == {"gateway", "worker"}

CaseOf(provider, raw, start, channel, agent, source, expected) ==
    [provider |-> provider, raw |-> raw, start |-> start, channel |-> channel,
     agent |-> agent, source |-> source, expected |-> expected]

Cases == {
    CaseOf("codex", "room", "gateway", "worker", "-", "channel", "worker"),
    CaseOf("codex", "thread", "worker", "gateway", "-", "parent", "gateway"),
    CaseOf("claude", "room", "gateway", "worker", "gateway", "channel", "worker"),
    CaseOf("codex", "room", "gateway", "-", "-", "default", "gateway"),
    CaseOf("codex", "room", "gateway", "-", "worker", "agent", "worker"),
    CaseOf("claude", "room", "worker", "-", "-", "default", "gateway"),
    CaseOf("claude", "thread", "gateway", "worker", "gateway", "parent", "worker"),
    CaseOf("agy", "room", "gateway", "-", "worker", "agent", "invalid"),
    CaseOf("antigravity", "room", "gateway", "worker", "-", "channel", "invalid"),
    CaseOf("agy", "room", "gateway", "gateway", "worker", "channel", "gateway")
}

VARIABLES input, host, pc, target, oldGate, owner, session, replies, refusals
vars == <<input, host, pc, target, oldGate, owner, session, replies, refusals>>

Policy == IF input.raw = "thread" THEN "room" ELSE input.raw
ChannelHome(raw) == IF raw = "room" THEN input.channel ELSE "-"
Source == IF ChannelHome(Policy) # "-"
          THEN IF Policy = input.raw THEN "channel" ELSE "parent"
          ELSE IF input.agent # "-" THEN "agent" ELSE "default"
Home == CASE Source \in {"channel", "parent"} -> ChannelHome(Policy)
          [] Source = "agent" -> input.agent
          [] OTHER -> "gateway"
Invalid == input.provider \in {"agy", "antigravity"} /\ Home # "gateway"

Permit(node, gen) ==
    [provider |-> input.provider, raw |-> input.raw, executor |-> node, generation |-> gen]
Binding(permit, nonce) == [permit |-> permit, host |-> host, nonce |-> nonce]
PriorGeneration == IF input.start = "worker" THEN 1 ELSE 0
Old == Binding(Permit(input.start, PriorGeneration), "old")
Cached == IF input.start = "worker" THEN Binding(Permit("gateway", 0), "cached") ELSE Old
Moving == target # input.start
Selections == {"channel", "parent", "agent", "default"}

Init ==
    /\ input \in Cases /\ host \in Hosts
    /\ pc = "select" /\ target = "-"
    /\ owner = Old.permit /\ oldGate = "owned"
    /\ session = Old /\ replies = {} /\ refusals = 0

Resolve ==
    /\ pc = "select"
    /\ pc' = IF Invalid THEN "invalid" ELSE Source
    /\ target' = IF Invalid THEN "-" ELSE Home
    /\ UNCHANGED <<owner, oldGate, session, replies, refusals>>

NextMessage ==
    /\ pc \in Selections
    /\ pc' \in IF Moving THEN {"held", "spawned"} ELSE {"admitted"}
    /\ UNCHANGED <<target, owner, oldGate, session, replies, refusals>>

Retire ==
    /\ pc \in {"held", "spawned"}
    /\ oldGate' = IF FenceOld THEN "closed" ELSE oldGate
    /\ pc' = "retired"
    /\ UNCHANGED <<target, owner, session, replies, refusals>>

Transfer ==
    /\ pc = "retired"
    /\ owner' = Permit(target, owner.generation + 1)
    /\ pc' = "install"
    /\ UNCHANGED <<target, oldGate, session, replies, refusals>>

Install ==
    /\ pc = "install"
    /\ \E saved \in {session, Cached} :
        session' = IF saved.permit = owner THEN saved ELSE Binding(owner, "new")
    /\ pc' = "admitted"
    /\ UNCHANGED <<target, owner, oldGate, replies, refusals>>

Writers ==
    (IF oldGate = "owned" THEN {Old} ELSE {}) \cup
    (IF session.permit = owner /\ owner.executor = target THEN {session} ELSE {})

Start ==
    /\ pc = "admitted" /\ session.permit = owner /\ owner.executor = target
    /\ pc' = "started"
    /\ UNCHANGED <<target, owner, oldGate, session, replies, refusals>>

FirstPost ==
    /\ pc \in {"started", "answered"}
    /\ \E writer \in Writers \ replies : replies' = replies \cup {writer}
    /\ pc' = "answered"
    /\ UNCHANGED <<target, owner, oldGate, session, refusals>>

Refuse ==
    /\ pc = "started" /\ Writers = {}
    /\ refusals' = refusals + 1 /\ pc' = "refused"
    /\ UNCHANGED <<target, owner, oldGate, session, replies>>

Advance ==
    /\ UNCHANGED <<input, host>>
    /\ (Resolve \/ NextMessage \/ Retire \/ Transfer \/ Install \/ Start \/ FirstPost \/ Refuse)

Next == Advance \/ (pc \in {"invalid", "answered", "refused"} /\ UNCHANGED vars)
Spec == Init /\ [][Next]_vars /\ WF_vars(Advance)

TypeOK ==
    /\ input \in Cases /\ host \in Hosts /\ FenceOld \in BOOLEAN
    /\ pc \in Selections \cup {"select", "invalid", "held", "spawned", "retired", "install",
                              "admitted", "started", "answered", "refused"}
    /\ target \in Nodes \cup {"-"} /\ oldGate \in {"owned", "closed"}
    /\ owner.executor \in Nodes /\ owner.generation \in 0..2 /\ refusals \in 0..1
    /\ owner.provider = input.provider /\ owner.raw = input.raw
    /\ session.host = host /\ replies \subseteq {Old, session}

HomePolicy ==
    /\ (pc \in Selections => pc = input.source)
    /\ (pc # "select" =>
        IF input.expected = "invalid"
        THEN pc = "invalid" /\ target = "-" /\ replies = {} /\ owner = Old.permit
        ELSE pc # "invalid" /\ target = input.expected)

NoForeignPermitHost ==
    pc \in {"admitted", "started", "answered"} =>
        /\ owner = Permit(input.expected, IF Moving THEN PriorGeneration + 1 ELSE PriorGeneration)
        /\ session.permit = owner
        /\ IF Moving THEN session.nonce = "new" ELSE session = Old

OneReply == Cardinality(replies) <= 1 /\ refusals = 0
NoOldReply ==
    \A writer \in replies :
        /\ pc = "answered" /\ writer = session /\ writer.permit = owner
        /\ (Moving => writer.nonce # Old.nonce)

FirstAnswer ==
    <>(IF input.expected = "invalid" THEN pc = "invalid"
       ELSE pc = "answered" /\ replies = {session} /\ refusals = 0
            /\ owner.executor = input.expected /\ session.permit = owner)
====
