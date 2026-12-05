---- MODULE SessionHostSelection ----
\* Precedes TmuxSession!PlanCold and HerdrSession!StartLaunch on a registered channel.
\* A pending Herdr execution at the previously approved endpoint is the occupied-row case.
VARIABLES policy, pending, phase, applied, outcome

vars == <<policy, pending, phase, applied, outcome>>

Policies == [tui: BOOLEAN, explicit: {"absent", "pinned", "unknown"},
             tmux: BOOLEAN, fallback: {"absent", "local", "remote", "unknown"}]

Approved == IF pending THEN "pinned" ELSE "tmux"
Overlap == policy.tmux /\ policy.explicit # "absent"
BadReference == policy.explicit = "unknown" \/ policy.fallback = "unknown"
NonTuiHerdr == ~policy.tui /\ policy.explicit # "absent"
Invalid == Overlap \/ BadReference \/ NonTuiHerdr
MissingDefault == policy.tui /\ policy.explicit = "absent" /\ ~policy.tmux
                  /\ policy.fallback = "absent"

Requested == CASE policy.explicit = "pinned" -> "pinned"
               [] policy.tmux \/ ~policy.tui \/ policy.fallback = "absent" -> "tmux"
               [] OTHER -> policy.fallback

Init == /\ policy \in Policies
        /\ pending \in BOOLEAN
        /\ pending => policy.tui
        /\ phase = "yaml" /\ applied = Approved /\ outcome = "none"

RejectBoot == /\ phase = "yaml" /\ Invalid
              /\ phase' = "boot_error" /\ UNCHANGED <<policy, pending, applied, outcome>>

Audit == /\ phase = "yaml"
         /\ phase' = "audit"
         /\ outcome' = CASE BadReference -> "unknown_endpoint"
                         [] Overlap -> "conflict"
                         [] NonTuiHerdr -> "non_tui"
                         [] MissingDefault -> "missing_default"
                         [] OTHER -> "ok"
         /\ UNCHANGED <<policy, pending, applied>>

SelectBoot == /\ phase = "yaml" /\ ~Invalid
              /\ phase' = "installed"
              /\ applied' = IF pending /\ Requested # Approved THEN Approved ELSE Requested
              /\ UNCHANGED <<policy, pending, outcome>>

ProtectPending == /\ phase = "installed" /\ pending
                  /\ phase' = "pending_kept" /\ UNCHANGED <<policy, pending, applied, outcome>>

RefuseRemote == /\ phase = "installed" /\ ~pending /\ applied = "remote"
                /\ phase' = "remote_refusal" /\ UNCHANGED <<policy, pending, applied, outcome>>

NewHerdr == /\ phase = "installed" /\ ~pending /\ applied \in {"pinned", "local"}
            /\ phase' = "new_herdr" /\ UNCHANGED <<policy, pending, applied, outcome>>

NewTmux == /\ phase = "installed" /\ ~pending /\ policy.tui /\ applied = "tmux"
           /\ phase' = "new_tmux" /\ UNCHANGED <<policy, pending, applied, outcome>>

OutsideTui == /\ phase = "installed" /\ ~policy.tui
              /\ phase' = "outside_tui" /\ UNCHANGED <<policy, pending, applied, outcome>>

Done == /\ phase \notin {"yaml", "installed"} /\ UNCHANGED vars
Next == RejectBoot \/ Audit \/ SelectBoot \/ ProtectPending \/ RefuseRemote \/ NewHerdr \/ NewTmux \/ OutsideTui \/ Done

AfterBoot == phase \in {"installed", "pending_kept", "remote_refusal", "new_herdr", "new_tmux", "outside_tui"}
VacantBoot == AfterBoot /\ ~pending

DefaultSelectsHerdr == (VacantBoot /\ policy.tui /\ policy.explicit = "absent" /\ ~policy.tmux
                         /\ policy.fallback \in {"local", "remote"})
                        => applied = policy.fallback
ExplicitHerdrWins == (VacantBoot /\ policy.explicit = "pinned") => applied = "pinned"
TmuxExceptionWins == (VacantBoot /\ policy.tmux) => applied = "tmux"
LegacyAndHeadlessStillBoot == (VacantBoot /\ policy.explicit = "absent"
                               /\ (~policy.tui \/ policy.fallback = "absent")) => applied = "tmux"
InvalidConfigCannotBoot == Invalid => ~AfterBoot
AuditRejectsBadAssignments == (phase = "audit" /\ (Invalid \/ MissingDefault)) => outcome # "ok"
AuditSucceedsWithCoverage == (phase = "audit" /\ ~Invalid /\ ~MissingDefault) => outcome = "ok"
PendingExecutionIsProtected == (AfterBoot /\ pending)
                               => applied = "pinned" /\ phase \in {"installed", "pending_kept"}
RemoteIsNeverCreatedHere == applied = "remote" => phase \in {"installed", "remote_refusal"}
CreateUsesSelection == /\ (phase = "new_herdr" => applied \in {"pinned", "local"})
                       /\ (phase = "new_tmux" => applied = "tmux")
OutsideTuiNeverCreates == ~policy.tui => phase \notin {"new_herdr", "new_tmux"}
====
