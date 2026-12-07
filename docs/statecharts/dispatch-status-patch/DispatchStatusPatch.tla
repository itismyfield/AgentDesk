---- MODULE DispatchStatusPatch ----
EXTENDS Naturals

VARIABLES status, previous, outcome, writes, terminalEffects, broadcasts

Active == {"pending", "dispatched"}
Terminal == {"completed", "failed", "cancelled"}
Statuses == Active \cup Terminal
PatchTargets == Statuses \ {"completed"}

Init == /\ status \in Statuses
        /\ previous = status
        /\ outcome = "Ready"
        /\ writes = 0
        /\ terminalEffects = 0
        /\ broadcasts = 0

Apply(target) ==
    /\ status \in Active
    /\ target # status
    /\ status' = target
    /\ previous' = status
    /\ outcome' = "Apply"
    /\ writes' = 1
    /\ terminalEffects' = IF target \in Terminal THEN 1 ELSE 0
    /\ broadcasts' = 1

Skip(action) ==
    /\ UNCHANGED status
    /\ previous' = status
    /\ outcome' = action
    /\ writes' = 0
    /\ terminalEffects' = 0
    /\ broadcasts' = 0

RejectTerminal(target) == /\ status \in Terminal
                          /\ target # status
                          /\ Skip("RejectTerminal")

SameStatus(target) == /\ target = status
                      /\ Skip("SameStatus")

Next == \E target \in PatchTargets:
    Apply(target) \/ RejectTerminal(target) \/ SameStatus(target)

TerminalPreserved == previous \in Terminal => status = previous
SkippedHasNoEffects == outcome \in {"RejectTerminal", "SameStatus"} =>
    /\ status = previous
    /\ writes = 0
    /\ terminalEffects = 0
    /\ broadcasts = 0

====
