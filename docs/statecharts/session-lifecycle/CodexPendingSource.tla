---- MODULE CodexPendingSource ----
\* One Codex execution whose first hook can precede its rollout file.
CONSTANTS TickResolves
VARIABLES rollout, binding, hooks
vars == <<rollout, binding, hooks>>

Init == rollout = "absent" /\ binding = "none" /\ hooks = "start"

Observe == IF rollout = "written" THEN "bound" ELSE "pending"

StartHook ==
    /\ hooks = "start" /\ hooks' = "running"
    /\ binding' = Observe /\ UNCHANGED rollout

WriteRollout ==
    /\ rollout = "absent" /\ rollout' = "written"
    /\ UNCHANGED <<binding, hooks>>

\* A long first turn may never reach this hook.
LaterHook ==
    /\ hooks = "running" /\ hooks' = "ended"
    /\ binding' = IF binding = "bound" THEN "bound" ELSE Observe
    /\ UNCHANGED rollout

Tick ==
    /\ TickResolves /\ binding = "pending" /\ rollout = "written"
    /\ binding' = "bound" /\ UNCHANGED <<rollout, hooks>>

Next == StartHook \/ WriteRollout \/ LaterHook \/ Tick
Spec == Init /\ [][Next]_vars /\ WF_vars(StartHook) /\ WF_vars(WriteRollout) /\ WF_vars(Tick)

BoundOnlyWritten == binding = "bound" => rollout = "written"
PendingBinds == (binding = "pending") ~> (binding = "bound")
====
