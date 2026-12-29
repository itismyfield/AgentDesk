---------------------- MODULE AttachedThreadStart ----------------------
CONSTANT Legacy
VARIABLES phase, provider, source, live, present, cache, move, cwd, result
vars == <<phase, provider, source, live, present, cache, move, cwd, result>>

Init ==
    /\ phase = "Ready"
    /\ provider \in {"Codex", "Claude", "agy"}
    /\ source \in {"attached", "ordinary", "changed"}
    /\ live = FALSE /\ present = TRUE /\ cache = "empty"
    /\ move = FALSE /\ cwd = "unset" /\ result = "none"

Register ==
    /\ phase = "Ready" /\ source = "attached"
    /\ phase' = "Registered" /\ move' = TRUE
    /\ UNCHANGED <<provider, source, live, present, cache, cwd, result>>

Pick == IF source = "changed" THEN "configured"
        ELSE IF source = "attached" /\ (~Legacy \/ move) THEN "saved"
        ELSE IF cache # "empty" THEN cache ELSE "parent"

TakeOver ==
    /\ phase = "Registered"
    /\ phase' = "Managed" /\ move' = FALSE /\ live' = TRUE
    /\ cwd' = Pick /\ result' = "original"
    /\ UNCHANGED <<provider, source, present, cache>>

Restart ==
    /\ phase = "Managed"
    /\ phase' = "Restarted" /\ live' \in BOOLEAN /\ present' \in BOOLEAN
    /\ cache' \in {"empty", "parent", "saved"}
    /\ UNCHANGED <<provider, source, move, cwd, result>>

Resolve ==
    /\ phase = "Restarted" \/ (phase = "Ready" /\ source # "attached")
    /\ phase' = "Selected" /\ cwd' = Pick
    /\ UNCHANGED <<provider, source, live, present, cache, move, result>>

Refuse ==
    /\ phase = "Selected" /\ cwd = "saved" /\ ~present
    /\ phase' = "Stopped" /\ result' = "missing"
    /\ UNCHANGED <<provider, source, live, present, cache, move, cwd>>

Dispatch ==
    /\ phase = "Selected" /\ (cwd # "saved" \/ present)
    /\ phase' = "Sent"
    /\ result' = CASE source # "attached" -> "normal"
                   [] cwd = "saved" -> IF live THEN "continued" ELSE "resumed"
                   [] live /\ provider = "Codex" -> "replaced"
                   [] OTHER -> "unverified"
    /\ UNCHANGED <<provider, source, live, present, cache, move, cwd>>

Next == Register \/ TakeOver \/ Restart \/ Resolve \/ Refuse \/ Dispatch
        \/ (phase \in {"Stopped", "Sent"} /\ UNCHANGED vars)

First == phase = "Managed" => cwd = "saved" /\ ~move
Continuity == present /\ phase = "Sent" => result # "replaced"
Attached == source = "attached" /\ phase \in {"Stopped", "Sent"} =>
    /\ cwd = "saved"
    /\ IF present THEN result \in {"continued", "resumed"} ELSE result = "missing"
Ordinary == phase = "Sent" /\ source # "attached" =>
    cwd = IF source = "changed" THEN "configured" ELSE "parent"
=========================================================================
