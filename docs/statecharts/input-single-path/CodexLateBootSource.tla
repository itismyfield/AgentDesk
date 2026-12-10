---- MODULE CodexLateBootSource ----
\* #7651 D11: a Codex TUI source discovered after the first boot scan. Before: the source tick
\* re-attached a legacy watcher (restore_retry). After: no watcher; activity admits the exact
\* verified source as Bound and the existing input owner is woken once.
EXTENDS Naturals
CONSTANTS Mode, Verified
\* Mode \in {"before", "after", "NoWake", "WakeUnverified"}
VARIABLES phase, bound, watchers, ready, woken, queue, admitted
vars == <<phase, bound, watchers, ready, woken, queue, admitted>>

Init == /\ phase = "boot" /\ bound = FALSE /\ watchers = 0 /\ ready = FALSE
        /\ woken = FALSE /\ queue = 1 /\ admitted = 0

\* restore_retry.rs:7 restore_tmux_watchers -> restore.rs:17: the boot scan sees no source.
BootScan == /\ phase = "boot" /\ phase' = "unbound"
            /\ UNCHANGED <<bound, watchers, ready, woken, queue, admitted>>

\* source_tick.rs:184 codex_source_phase -> rehydrate_codex_source_bindings: late discovery binds
\* the same native source (runtime binding + row_end_pass kept).
Discover == /\ phase = "unbound" /\ phase' = "bound" /\ bound' = TRUE
            /\ UNCHANGED <<watchers, ready, woken, queue, admitted>>

\* Before: restore_retry after_rehydration -> restore.rs watcher submit (removed).
LegacyAttach == /\ Mode = "before" /\ phase = "bound" /\ watchers = 0
                /\ watchers' = 1 /\ ready' = TRUE
                /\ UNCHANGED <<phase, bound, woken, queue, admitted>>

\* After: exact_bound.rs:26 codex_owner admits only a verified exact source (activity.rs:497).
ExactAdmit == /\ Mode # "before" /\ phase = "bound" /\ ~ready
              /\ (Verified \/ Mode = "WakeUnverified")
              /\ ready' = TRUE
              /\ UNCHANGED <<phase, bound, watchers, woken, queue, admitted>>

\* After: source_tick.rs:151,205 wake_exact_codex_owners -> backstop.rs:218,812 owner wake, once.
Wake == /\ Mode \in {"after", "WakeUnverified"} /\ phase = "bound" /\ ~woken
        /\ (Verified \/ Mode = "WakeUnverified")
        /\ woken' = TRUE
        /\ UNCHANGED <<phase, bound, watchers, ready, queue, admitted>>

\* Repeated source ticks: the WOKEN set and the watcher check make them no-ops.
Tick == /\ phase = "bound"
        /\ UNCHANGED vars

\* The queue owner takes the original head once when Ready and woken (watcher = legacy wake).
Admit == /\ queue = 1 /\ ready /\ (woken \/ watchers > 0)
         /\ queue' = 0 /\ admitted' = admitted + 1
         /\ UNCHANGED <<phase, bound, watchers, ready, woken>>

Next == BootScan \/ Discover \/ LegacyAttach \/ ExactAdmit \/ Wake \/ Admit \/ Tick
Spec == Init /\ [][Next]_vars /\ WF_vars(BootScan) /\ WF_vars(Discover)
        /\ WF_vars(LegacyAttach) /\ WF_vars(ExactAdmit) /\ WF_vars(Wake) /\ WF_vars(Admit)

TypeOK == queue \in {0, 1} /\ admitted \in 0..2 /\ watchers \in 0..1
NoLegacyWatcher == watchers = 0
OriginalPreserved == queue + admitted = 1
NoDuplicateAdmission == admitted <= 1
NoUnverifiedReady == ready => (Verified \/ watchers > 0)
ConfirmedProgress == Verified => <>(admitted = 1)
====
