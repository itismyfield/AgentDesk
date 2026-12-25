---- MODULE HerdrComposerWaitCause ----
\* #8161 S0: a herdr Claude first input whose 10s composer readiness budget ends.
\* Code: claude/herdr_turn/composer.rs `when_idle` -> readiness/watched.rs `expired`.
\* Values come only from the design entry tables (report-r2-design.md §3, §5):
\*   source: the wait's Source at its first look (`Source::current`), "ok" | "none"
\*   fence:  continuation / pending / compact fences (watched.rs open/fenced), "none" | "open"
\*   launch: whether the execution started before this daemon run ("before") or in it ("this")
\* Actions: restart already happened (ledger empty); internal turns end (task-notification) and
\* wake the owner; a launch of this run may still publish its source (SessionStart).
\* #8081: this wait reads no screen. A running turn is known from the hooks and the transcript, and a
\* permission or question window holds nothing back (ClaudeInputSignal.tla).
\* #8128 U: the session's own turn (terminal input, background task-notification) runs while the
\* front waits on a restored source with no proof, and moves the transcript (own_moved). Before/Fixed
\* end that wait Unproven: Refused, the body dropped. Policy "U" keeps such a front held; the
\* turn's end proves the source and wakes the owner (turn boundary, held watch), restart re-drives it,
\* /stop ends the turn and drains the queue, /clear disposes of it with its notice. A quiet idle source
\* with no turn in flight (quiet_idle) keeps the resend ask, as does a lost older source.
\* Code (U): composer.rs `when_idle` names OwnTurn; first_input.rs keeps a Waits hold at the front.
EXTENDS Naturals

CONSTANTS Policy, Scenario, Mutant

ASSUME Policy \in {"Before", "Fixed", "U"}
ASSUME Scenario \in {"source_none", "fence", "healthy", "launching",
                      "own_moved", "own_restart", "own_stop", "own_clear",
                      "quiet_idle"}
ASSUME Mutant \in {"None", "SettleAnyNoSource", "NoWake", "RefuseMoved"}

MaxTurns == 2

VARIABLES queued, wake, turns, source, fence, cause, proved, own, moved, restarts

vars == <<queued, wake, turns, source, fence, cause, proved, own, moved, restarts>>

\* #8128 U scenarios: the session's own turn runs while the front waits; quiet_idle has none.
Own == Scenario \in {"own_moved", "own_restart", "own_stop", "own_clear"}
Unproven8128 == Own \/ Scenario = "quiet_idle"

launch == IF Scenario = "launching" THEN "this" ELSE "before"

Init ==
    /\ queued = "held"
    /\ wake = TRUE
    /\ turns = 0
    /\ source = IF Scenario \in {"source_none", "launching"} THEN "none" ELSE "ok"
    /\ fence = IF Scenario = "fence" THEN "open" ELSE "none"
    /\ cause = "unset"
    \* A restored source idle and unmoved but with no readiness proof (`observe_restored` None).
    /\ proved = ~Unproven8128
    \* own: "running" while the session's own turn is in flight, then "ended".
    /\ own = IF Own THEN "running" ELSE "none"
    \* The own turn moved the transcript inside the wait (watched.rs `moved`, windows spent).
    /\ moved = Own
    /\ restarts = 0

\* watched.rs `expired`: a moved transcript whose windows end without a proof is Refused; an unmoved
\* one is Retained. U: a transcript that the session's own turn moved waits as "OwnTurn".
UnprovenCause ==
    IF ~moved THEN "Unproven"
    ELSE IF Policy = "U" /\ Mutant # "RefuseMoved" THEN "OwnTurn"
    ELSE "Refused"

\* The cause `expired` names, in its own branch order: no source, open fence, no proof, then a proven
\* source whose pane runs another turn.
CauseOf ==
    IF source = "none" THEN "NoSource"
    ELSE IF fence = "open" THEN "Fenced"
    ELSE IF ~proved THEN UnprovenCause
    ELSE "Observed"

\* The hooks and the transcript show no running turn.
Idle == own # "running"
MayType == proved /\ source = "ok" /\ fence = "none" /\ Idle

\* Only a causeless wait settles: a lost source of an execution older than this run, or an unproven
\* idle source (unchanged since base).
Settles(c) ==
    \/ /\ Policy # "Before"
       /\ c = "NoSource"
       /\ (launch = "before" \/ Mutant = "SettleAnyNoSource")
    \/ c = "Unproven"

Attempt ==
    /\ queued = "held"
    /\ wake
    /\ wake' = FALSE
    /\ IF MayType
         THEN /\ queued' = "sent"
              /\ cause' = "none"
         ELSE /\ cause' = CauseOf
              \* "refused": dropped for good with its notice, no body kept (refused.rs).
              /\ queued' = CASE Settles(CauseOf) -> "settled"
                              [] CauseOf = "Refused" -> "refused"
                              [] OTHER -> "held"
    /\ UNCHANGED <<turns, source, fence, proved, own, moved, restarts>>

\* A subagent task-notification turn ends and proves the source; the owner wakes. It clears no
\* missing source or fence.
InternalTurnEnd ==
    /\ ~Unproven8128
    /\ turns < MaxTurns
    /\ turns' = turns + 1
    /\ wake' = (queued = "held")
    /\ proved' = TRUE
    /\ UNCHANGED <<queued, source, fence, cause, own, moved, restarts>>

\* A launch of this run publishes its source late; the preparation watch wakes the owner.
SourceAppears ==
    /\ launch = "this"
    /\ source = "none"
    /\ source' = "ok"
    /\ wake' = (queued = "held")
    /\ UNCHANGED <<queued, turns, fence, cause, proved, own, moved, restarts>>

\* The held watch (first_input.rs probe, held_watch.rs `LOOK`): the proof and no running turn wake a
\* held front once.
WatchLook ==
    /\ Mutant # "NoWake"
    /\ queued = "held"
    /\ ~wake
    /\ MayType
    /\ wake' = TRUE
    /\ UNCHANGED <<queued, turns, source, fence, cause, proved, own, moved, restarts>>

\* The own turn ends with its Stop: the source is proven (readiness/mod.rs `evidence`) and the turn
\* boundary wakes a held owner (drive.rs `run`). /stop is the only end of own_stop's turn.
OwnTurnEnd ==
    /\ own = "running"
    /\ Scenario # "own_stop"
    /\ own' = "ended"
    /\ proved' = TRUE
    /\ wake' = (queued = "held" /\ Mutant # "NoWake")
    /\ UNCHANGED <<queued, turns, source, fence, cause, moved, restarts>>

\* /stop interrupts the own turn (its Stop proves the source) and drains the pending queue
\* (commands/stop.rs `after_native_publish` -> `schedule_text_stop_pending_queue_drain`).
StopCommand ==
    /\ Scenario = "own_stop"
    /\ own = "running"
    /\ own' = "ended"
    /\ proved' = TRUE
    /\ wake' = (queued = "held" /\ Mutant # "NoWake")
    /\ UNCHANGED <<queued, turns, source, fence, cause, moved, restarts>>

\* A daemon restart keeps the held front in the durable queue; the boot drive grants it again.
Restart ==
    /\ Scenario = "own_restart"
    /\ queued = "held"
    /\ restarts = 0
    /\ restarts' = 1
    /\ wake' = (Mutant # "NoWake")
    /\ UNCHANGED <<queued, turns, source, fence, cause, proved, own, moved>>

\* /clear discards the channel's queue with its reply (commands/control.rs
\* `clear_channel_session_state_with_session_key`): the person disposed of the input.
ClearCommand ==
    /\ Scenario = "own_clear"
    /\ queued = "held"
    /\ queued' = "cleared"
    /\ UNCHANGED <<wake, turns, source, fence, cause, proved, own, moved, restarts>>

Moves == Attempt \/ InternalTurnEnd \/ SourceAppears \/ WatchLook \/ OwnTurnEnd \/ StopCommand
         \/ Restart \/ ClearCommand

\* Nothing left to do: the input is resolved, or held with no wake (the stuck case).
Quiet == ~ENABLED Moves /\ UNCHANGED vars

Next == Moves \/ Quiet

Spec == Init /\ [][Next]_vars
        /\ WF_vars(Attempt) /\ WF_vars(InternalTurnEnd) /\ WF_vars(SourceAppears)
        /\ WF_vars(WatchLook) /\ WF_vars(OwnTurnEnd) /\ WF_vars(StopCommand) /\ WF_vars(Restart)
        /\ WF_vars(ClearCommand)

TypeOK ==
    /\ queued \in {"held", "sent", "settled", "refused", "cleared"}
    /\ wake \in BOOLEAN
    /\ turns \in 0..MaxTurns
    /\ source \in {"ok", "none"}
    /\ fence \in {"none", "open"}
    /\ cause \in {"unset", "none", "NoSource", "Fenced", "Observed", "Unproven", "Refused",
                  "OwnTurn"}
    /\ proved \in BOOLEAN
    /\ own \in {"none", "running", "ended"}
    /\ moved \in BOOLEAN
    /\ restarts \in 0..1

\* No key reaches a pane without its source, with an open fence, or into a turn that still runs.
KeysNeedProof == queued = "sent" => MayType

\* Settlement is never taken for a wait some later look can still clear.
SettleOnlyCauseless == queued = "settled" => cause \in {"NoSource", "Unproven"}

\* #8128 U, the person's input is never lost silently: it leaves unsent only by a settlement that keeps
\* the original with its resend ask, and only when no own turn left a trace this wait saw (a lost
\* older source or a quiet idle one), or by the person's own /clear. Refused (dropped) never.
NoSilentLoss ==
    /\ queued # "refused"
    /\ queued = "settled" => cause \in {"NoSource", "Unproven"}

\* Liveness: the input is eventually sent or settled with its notice.
Resolution == <>(queued \in {"sent", "settled"})

\* A launch of this run whose source arrives late still delivers instead of settling (launching configs only).
LaunchDelivers == <>(queued = "sent")

\* #8128 U: a front held under the session's own turn is eventually delivered (own configs but clear).
OwnDelivers == <>(queued = "sent")

\* /clear during the own turn: delivered first, or disposed of by the person's command.
ClearResolves == <>(queued \in {"sent", "cleared"})

====
