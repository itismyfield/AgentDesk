-------------------------- MODULE SessionHostSelection --------------------------
EXTENDS Naturals

VARIABLES policy, occupied, phase, installed, mirror

vars == <<policy, occupied, phase, installed>>
allvars == <<vars, mirror>>

Policies == [tui: BOOLEAN, pin: {"absent", "pinned", "unknown"},
             fallback: {"absent", "local", "remote", "unknown"}]

Invalid == \/ policy.pin = "unknown" \/ policy.fallback = "unknown"
           \/ policy.pin # "absent" /\ ~policy.tui
Unassigned == policy.tui /\ policy.pin = "absent" /\ policy.fallback = "absent"

Requested == CASE policy.pin = "pinned" -> "pinned"
               [] ~policy.tui -> "nonterminal"
               [] Unassigned -> "unconfigured"
               [] OTHER -> policy.fallback

Init == /\ policy \in Policies
        /\ occupied \in BOOLEAN
        /\ occupied => policy.tui
        /\ phase = "read"
        /\ installed = "none"
        /\ mirror = "unused"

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
                     [] installed = "nonterminal" -> "outside_tui"
                     [] installed = "remote" -> "refused_remote"
                     [] installed = "unconfigured" -> "refused_unconfigured"
                     [] OTHER -> "start_session"
        /\ UNCHANGED <<policy, occupied, installed>>

Done == /\ phase \notin {"read", "installed"}
        /\ UNCHANGED vars

Next == /\ (Audit \/ Boot \/ Turn \/ Done)
        /\ UNCHANGED mirror

InvalidPolicyCannotInstall == Invalid => installed = "none"
AuditRequiresCoverage == phase \in {"audit_refused", "audit_ok"}
                         => (phase = "audit_refused" <=> Invalid \/ Unassigned)
OccupiedChannelKeepsApproval == occupied /\ installed # "none"
                                => installed = "pinned" /\ phase \in {"installed", "kept"}
EmptyChannelUsesRequestedHost == ~occupied /\ installed # "none" => installed = Requested
StartUsesLocalSelection == /\ (phase = "start_session" => policy.tui /\ installed \in {"local", "pinned"})
                           /\ (installed = "nonterminal" => ~policy.tui /\ phase \in {"installed", "outside_tui"})
                           /\ (installed = "unconfigured" => phase \in {"installed", "refused_unconfigured"})
                           /\ (installed = "remote" => phase \in {"installed", "refused_remote"})
MirrorEndpoint == <<"execution-node", "default", "/hc.sock", "agentdesk">>
MirrorExecution == [owner |-> "owner-1", pane |-> "pane-1", session |-> "session-1"]
MirrorCases == {"matching", "local execution", "changed local node", "unknown local node",
                "wrong node", "wrong key", "wrong socket", "wrong session", "unknown location",
                "pending row", "approved source changed", "unresolved hold",
                "retired explicit candidate", "retired omitted fallback", "supported replacement"}

MirrorLocation(scenario) ==
    CASE scenario = "wrong node" -> [MirrorEndpoint EXCEPT ![1] = "another-node"]
      [] scenario = "wrong key" -> [MirrorEndpoint EXCEPT ![2] = "another-endpoint"]
      [] scenario = "wrong socket" -> [MirrorEndpoint EXCEPT ![3] = "/another.sock"]
      [] scenario = "wrong session" -> [MirrorEndpoint EXCEPT ![4] = "another-session"]
      [] scenario = "unknown location" -> <<>>
      [] OTHER -> MirrorEndpoint

MirrorInit ==
    /\ policy = [tui |-> TRUE, pin |-> "pinned", fallback |-> "absent"]
    /\ occupied = TRUE /\ phase = "read" /\ installed = "none"
    /\ \E scenario \in MirrorCases, entry \in {"boot", "cli", "doctor"}:
        mirror = [scenario |-> scenario, entry |-> entry, stage |-> "pending",
                  approved |-> "previous", applied |-> "previous", writes |-> 0,
                  execution |-> MirrorExecution]

\* The shortcut in blocks applies only to a first mapping. A previously approved source in
\* this check is an endpoint whose mode or home would change.
MirrorRowAllows ==
    LET scenario == mirror.scenario
        local == CASE scenario = "local execution" -> MirrorEndpoint[1]
                   [] scenario = "unknown local node" -> ""
                   [] OTHER -> "mirror-node"
        previousLocal == IF scenario = "changed local node" THEN "old-mirror-node" ELSE local
    IN  /\ previousLocal = local
        /\ MirrorLocation(scenario) = MirrorEndpoint
        /\ local /= "" /\ local /= MirrorEndpoint[1]
        /\ scenario /= "pending row"
        /\ scenario \notin {"approved source changed", "retired omitted fallback"}

RetiredCandidate == mirror.scenario = "retired explicit candidate"
RetiredFallback == mirror.scenario \in {"retired omitted fallback", "supported replacement"}
MirrorEligible ==
    /\ MirrorRowAllows /\ mirror.scenario /= "unresolved hold"
    /\ ~RetiredCandidate
RetirementChecked == IF RetiredFallback THEN "refused" ELSE mirror.applied

ApproveMirror ==
    /\ mirror.stage = "pending" /\ mirror.entry = "boot"
    /\ MirrorEligible
    /\ mirror' = [mirror EXCEPT !.stage = "approved", !.approved = "candidate",
                                !.applied = "candidate", !.writes = @ + 1]
    /\ UNCHANGED vars

RefuseMirror ==
    /\ mirror.stage = "pending" /\ mirror.entry = "boot"
    /\ ~MirrorEligible
    /\ mirror' = [mirror EXCEPT !.stage = "refused", !.applied = RetirementChecked]
    /\ UNCHANGED vars

ObserveMirror ==
    /\ mirror.stage = "pending" /\ mirror.entry /= "boot"
    /\ mirror' = [mirror EXCEPT !.stage = "observed", !.applied = RetirementChecked]
    /\ UNCHANGED vars

MirrorDone == mirror.stage /= "pending" /\ UNCHANGED allvars

MirrorNext == ApproveMirror \/ RefuseMirror \/ ObserveMirror \/ MirrorDone

MirrorKeepsExecution == mirror.execution = MirrorExecution

MirrorRejectsUnsafe ==
    (mirror.scenario \notin {"matching", "supported replacement"} \/ mirror.entry /= "boot") =>
        /\ mirror.approved = "previous" /\ mirror.writes = 0
        /\ mirror.applied =
            IF RetiredFallback /\ mirror.stage /= "pending" THEN "refused" ELSE "previous"

MirrorBootApprovesMatch ==
    (mirror.stage /= "pending" /\ mirror.scenario \in {"matching", "supported replacement"}
        /\ mirror.entry = "boot") =>
        /\ mirror.approved = "candidate" /\ mirror.applied = "candidate" /\ mirror.writes = 1
====
