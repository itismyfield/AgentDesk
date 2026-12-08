------------------------ MODULE InputImmediateInjection ------------------------
EXTENDS Naturals

Sources == {"discord", "imessage", "http", "routine", "decision", "handoff"}
Sessions == {"channel", "fresh"}

VARIABLES origin, activity, requested, stage, target, writes
vars == <<origin, activity, requested, stage, target, writes>>

Init ==
    /\ origin \in Sources
    /\ activity \in {"idle", "busy"}
    /\ requested \in Sessions
    /\ stage = "admitted"
    /\ target = "none"
    /\ writes = 0

SelectSession ==
    /\ stage = "admitted"
    /\ target' = requested
    /\ stage' = "selected"
    /\ UNCHANGED <<origin, activity, requested, writes>>

Inject ==
    /\ stage = "selected"
    /\ writes' = writes + 1
    /\ stage' = "submitted"
    /\ UNCHANGED <<origin, activity, requested, target>>

Next == SelectSession \/ Inject
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

RightSession ==
    /\ stage # "admitted" => target = requested
    /\ writes = IF stage = "submitted" THEN 1 ELSE 0
ReadyToInject == stage = "selected" => ENABLED Inject
Delivery == stage = "admitted" ~> stage = "submitted"

===============================================================================
