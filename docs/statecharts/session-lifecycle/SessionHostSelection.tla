-------------------------- MODULE SessionHostSelection --------------------------
VARIABLES policy, occupied, phase, installed

vars == <<policy, occupied, phase, installed>>

Policies == [tui: BOOLEAN, pin: {"absent", "pinned", "unknown"},
             tmux: BOOLEAN, fallback: {"absent", "local", "remote", "unknown"}]

Invalid == \/ policy.pin = "unknown" \/ policy.fallback = "unknown"
           \/ policy.pin # "absent" /\ (policy.tmux \/ ~policy.tui)
Unassigned == policy.tui /\ policy.pin = "absent" /\ ~policy.tmux
              /\ policy.fallback = "absent"

Requested == CASE policy.pin = "pinned" -> "pinned"
               [] policy.tmux \/ ~policy.tui \/ policy.fallback = "absent" -> "tmux"
               [] OTHER -> policy.fallback

Init == /\ policy \in Policies
        /\ occupied \in BOOLEAN
        /\ occupied => policy.tui
        /\ phase = "read"
        /\ installed = "none"

Audit == /\ phase = "read"
         /\ phase' = IF Invalid \/ Unassigned THEN "audit_refused" ELSE "audit_ok"
         /\ UNCHANGED <<policy, occupied, installed>>

Boot == /\ phase = "read"
        /\ IF Invalid
           THEN /\ phase' = "boot_error" /\ UNCHANGED installed
           ELSE /\ phase' = "installed"
                /\ installed' = IF occupied THEN "pinned" ELSE Requested
        /\ UNCHANGED <<policy, occupied>>

Turn == /\ phase = "installed"
        /\ phase' = CASE occupied -> "kept"
                     [] ~policy.tui -> "outside_tui"
                     [] installed = "remote" -> "refused_remote"
                     [] installed = "tmux" -> "start_tmux"
                     [] OTHER -> "start_herdr"
        /\ UNCHANGED <<policy, occupied, installed>>

Done == /\ phase \notin {"read", "installed"}
        /\ UNCHANGED vars

Next == Audit \/ Boot \/ Turn \/ Done

InvalidPolicyCannotInstall == Invalid => installed = "none"
AuditRequiresCoverage == phase \in {"audit_refused", "audit_ok"}
                         => (phase = "audit_refused" <=> Invalid \/ Unassigned)
OccupiedChannelKeepsApproval == occupied /\ installed # "none"
                                => installed = "pinned" /\ phase \in {"installed", "kept"}
EmptyChannelUsesRequestedHost == ~occupied /\ installed # "none" =>
    /\ (policy.pin = "pinned" => installed = "pinned")
    /\ (policy.tmux \/ ~policy.tui \/ Unassigned => installed = "tmux")
    /\ (policy.tui /\ policy.pin = "absent" /\ ~policy.tmux /\ ~Unassigned
        => installed = policy.fallback)
StartUsesLocalSelection == /\ (phase = "start_herdr" => installed \in {"local", "pinned"})
                           /\ (phase = "start_tmux" => installed = "tmux")
                           /\ (phase \in {"start_herdr", "start_tmux"} => policy.tui)
                           /\ (installed = "remote" => phase \in {"installed", "refused_remote"})
====
