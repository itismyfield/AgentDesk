------------------------ MODULE InputImmediateInjection ------------------------
\* One admitted front of the input owner, from admission to its single write.
\* Ordinary sources take the channel's session the same way whatever their origin: a running turn
\* is joined, an idle one gets its own turn. A restart's greeting and a fresh routine open a session
\* of their own and never join a running turn; the greeting starts only under its permit.
\* An earlier attempt's unsettled boot record never holds a front; only unfinished durable recovery
\* of the channel's row does, until that recovery settles.
EXTENDS Naturals

Ordinary == {"discord", "imessage", "http", "routine", "decision", "handoff"}
OwnSession == {"restart", "fresh_routine"}
Sources == Ordinary \cup OwnSession

VARIABLES origin, activity, occupied, boot, recovery, permit, stage, target, mode, writes
vars == <<origin, activity, occupied, boot, recovery, permit, stage, target, mode, writes>>

Init ==
    /\ origin \in Sources
    /\ activity \in {"idle", "busy", "unknown"}
    /\ occupied \in BOOLEAN
    /\ occupied => activity = "busy"
    /\ boot \in {"settled", "unsettled"}
    /\ recovery \in {"none", "pending"}
    /\ permit \in BOOLEAN
    /\ stage = "admitted"
    /\ target = "none"
    /\ mode = "none"
    /\ writes = 0

\* The channel's durable row from an earlier process is settled by its own owner.
SettleRecovery ==
    /\ recovery = "pending"
    /\ recovery' = "none"
    /\ UNCHANGED <<origin, activity, occupied, boot, permit, stage, target, mode, writes>>

\* The boot record's state is not read here: it never holds a front.
SelectSession ==
    /\ stage = "admitted"
    /\ recovery = "none"
    /\ target' = IF origin \in OwnSession THEN "successor" ELSE "channel"
    /\ mode' = IF origin \in OwnSession THEN "new_session"
               ELSE IF activity = "busy" THEN "join" ELSE "own_turn"
    /\ stage' = "selected"
    /\ UNCHANGED <<origin, activity, occupied, boot, recovery, permit, writes>>

Permitted == origin = "restart" => permit

RefuseGreeting ==
    /\ stage = "selected"
    /\ ~Permitted
    /\ stage' = "refused"
    /\ UNCHANGED <<origin, activity, occupied, boot, recovery, permit, target, mode, writes>>

Inject ==
    /\ stage = "selected"
    /\ Permitted
    /\ writes' = writes + 1
    /\ stage' = "submitted"
    /\ UNCHANGED <<origin, activity, occupied, boot, recovery, permit, target, mode>>

Next == SettleRecovery \/ SelectSession \/ RefuseGreeting \/ Inject
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

Selected == stage \in {"selected", "submitted", "refused"}

RightSession ==
    Selected => target = IF origin \in OwnSession THEN "successor" ELSE "channel"
SuccessorRequiresFreeMailbox == (Selected /\ origin \in OwnSession) => ~occupied
NeverJoinsAsNewSession == origin \in OwnSession => mode # "join"
NoOriginBranch ==
    (Selected /\ origin \in Ordinary) =>
        mode = IF activity = "busy" THEN "join" ELSE "own_turn"
WrittenOnce ==
    /\ writes <= 1
    /\ (writes = 1) = (stage = "submitted")
NoUnpermittedGreeting == (origin = "restart" /\ ~permit) => writes = 0
ReadyToInject == (stage = "selected" /\ Permitted) => ENABLED Inject

Delivery == (stage = "admitted" /\ Permitted) ~> stage = "submitted"
BootNeverHolds == (stage = "admitted" /\ boot = "unsettled" /\ Permitted) ~> stage = "submitted"

===============================================================================
