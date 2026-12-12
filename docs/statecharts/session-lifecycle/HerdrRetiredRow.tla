---- MODULE HerdrRetiredRow ----
\* A Herdr execution retired under a running turn (HTTP force cancel or live row end) and the
\* channel's sessions row status after it. Code base: 8caf0e5d8c80b7ebc29a62111b36b4fac7decf03;
\* Fence/Cleanup TRUE is the r4 fix (retired_status_fence.rs, herdr_row_end_live.rs disconnect_ended).
\* exec: hosted_execution state; row: sessions.status; nonce: active_turn_nonce (1 retired turn, 2 new).
\* bridge: the retired turn's reader. A force cancel settles it mutely (finalize.rs:203 keeps the
\* token uncancelled), so it keeps posting "working" every 30 s (stream_tick.rs:663).
\* lost: the inflight row the reader owned is gone or a successor's; ReaderStops TRUE is the r5 fix
\* (turn_bridge/session_row_writer.rs) that ends the reader's active writes from then on.
\* seen: a guarded save of the reader read its owned row as gone. FlushObserves TRUE (r5 fix 1) makes
\* the tick's dirty flush release the writer too; ToolGuard TRUE (r5 fix 1) makes a released reader's
\* tool frame record no tool mark or background child (stream_loop/tool_arms/session_activity.rs).
\* For repeated live end settlement and restart eligibility, see HerdrRetiredRowNotice.
EXTENDS Naturals
CONSTANTS Path, Fence, FenceNonce, Cleanup, NewTurns, Restarts, ReaderStops, FlushObserves, ToolGuard, ManualCleanup
VARIABLES exec, row, nonce, fresh, bridge, ended, refused, turns, restarts, pres, phase,
          lost, seen, lostWrite, oldOverNew, originalMirror, manualMirror

vars == <<exec, row, nonce, fresh, bridge, ended, refused, turns, restarts, pres, phase,
          lost, seen, lostWrite, oldOverNew, originalMirror, manualMirror>>
mirrorVars == <<originalMirror, manualMirror>>
readerVars == <<lost, seen, lostWrite, oldOverNew>>
Ended == {"disconnected", "idle"}

Mirror(k, c, n) == [logical |-> k, channel |-> c, execution |-> n, shape |-> "source"]
NoMirror == Mirror(0, 0, 0)
RetiringMirror == Mirror(1, 1, 1)
SuccessorMirror == Mirror(1, 1, 2)
PartialMirrors == {[RetiringMirror EXCEPT !.shape = k] :
                    k \in {"pending", "clear", "missingFile", "placeholder", "channel"}}
OwnedMirrors == PartialMirrors \cup {RetiringMirror}
Owns(m) == m.logical = 1 /\ m.channel = 1 /\ m.execution = 1

Init ==
    /\ originalMirror \in {NoMirror, RetiringMirror, SuccessorMirror,
                           Mirror(1, 1, 0), Mirror(1, 2, 1), Mirror(2, 1, 1)}
                         \cup (IF Path = "manual" THEN PartialMirrors ELSE {})
    /\ manualMirror = originalMirror
    /\ exec = "bound" /\ row = "turn_active" /\ nonce = 1 /\ fresh = TRUE /\ bridge = "alive"
    /\ ended = FALSE /\ refused = FALSE /\ turns = 0 /\ restarts = 0 /\ pres = "busy"
    /\ phase = "run" /\ lost = FALSE /\ seen = FALSE /\ lostWrite = FALSE /\ oldOverNew = FALSE

\* update_target WHERE (canonical_identity.rs:927) plus retired_revival_fence when Fence.
Blocked(s, n) ==
    /\ Fence /\ s = "turn_active" /\ exec = "retired" /\ row # "turn_active"
    /\ (~FenceNonce \/ n = 0 \/ n = nonce)

\* An accepted hook write sets status, the turn nonce it carries, and last_heartbeat.
Write(s, n) ==
    /\ row' = IF Blocked(s, n) THEN row ELSE s
    /\ nonce' = IF Blocked(s, n) \/ n = 0 THEN nonce ELSE n
    /\ fresh' = IF Blocked(s, n) THEN fresh ELSE TRUE
    /\ ended' = (ended \/ (exec = "retired" /\ row' \in Ended))

\* The retired turn's reader writing status s: stopped once lost under ReaderStops; an accepted
\* write after the loss or over the new turn's row is recorded.
ReaderWrite(s) ==
    IF ReaderStops /\ lost
    THEN UNCHANGED <<row, nonce, fresh, ended, lostWrite, oldOverNew>>
    ELSE /\ Write(s, 0)
         /\ lostWrite' = (lostWrite \/ (seen /\ ~Blocked(s, 0)))
         /\ oldOverNew' = (oldOverNew \/ (nonce = 2 /\ ~Blocked(s, 0)))

\* herdr_terminate.rs:606 retire_confirmed; queue.rs:464 force or herdr_row_end_live.rs:67. A force
\* cancel removes the reader's inflight row; the reader's first guarded save to read that is either
\* its tick preflight (stream_tick/runtime.rs) or its dirty flush (stream_tick.rs dirty_flush).
Retire ==
    /\ Path \in {"force", "live_end"}
    /\ UNCHANGED mirrorVars
    /\ phase = "run" /\ exec' = "retired"
    /\ phase' = IF Path = "force" THEN "postlude" ELSE "liveend"
    /\ seen' = (Path = "force")
    /\ \/ lost' = (Path = "force")
       \/ Path = "force" /\ lost' = FlushObserves
    /\ UNCHANGED <<row, nonce, fresh, bridge, ended, refused, turns, restarts, pres, lostWrite, oldOverNew>>

\* The next tick's preflight reads the row as gone and releases the writer.
NextPreflight ==
    /\ UNCHANGED mirrorVars
    /\ seen /\ ~lost /\ bridge = "alive" /\ lost' = TRUE
    /\ UNCHANGED <<exec, row, nonce, fresh, bridge, ended, refused, turns, restarts, pres, phase,
                   seen, lostWrite, oldOverNew>>

\* tool_arms.rs: a late tool frame marks tool use (session_observability.rs mark_session_tool_use_pg,
\* refused on disconnected/aborted and retired inactive rows) and registers a background child,
\* which always writes the parent's active_children.
ToolUse ==
    /\ UNCHANGED mirrorVars
    /\ bridge = "alive"
    /\ IF ToolGuard /\ lost
       THEN UNCHANGED <<row, lostWrite, oldOverNew>>
       ELSE /\ row' = IF row \in {"disconnected", "aborted"}
                         \/ (exec = "retired" /\ row # "turn_active")
                      THEN row ELSE "turn_active"
            /\ lostWrite' = (lostWrite \/ seen)
            /\ oldOverNew' = (oldOverNew \/ nonce = 2)
    /\ UNCHANGED <<exec, nonce, fresh, bridge, ended, refused, turns, restarts, pres, phase, lost, seen>>

\* cancel_effects.rs:382 -> http_force.rs:34 disconnect_retired_pg; the reader is not cancelled.
ForcePostlude ==
    /\ UNCHANGED mirrorVars
    /\ phase = "postlude" /\ phase' = "done" /\ row' = "disconnected" /\ ended' = TRUE
    /\ UNCHANGED <<exec, nonce, fresh, bridge, refused, turns, restarts, pres, readerVars>>

\* herdr_row_end_live.rs:83-93: (fix) disconnect_ended, then settle_captured, then cancel the reader.
\* One atomic step: the model does not check the order inside it; a PG test pins disconnect first.
LiveEnd ==
    /\ UNCHANGED mirrorVars
    /\ phase = "liveend" /\ phase' = "done"
    /\ row' = IF Cleanup THEN "disconnected" ELSE row
    /\ ended' = (ended \/ Cleanup)
    /\ bridge' = IF bridge = "alive" THEN "exiting" ELSE bridge
    /\ lost' = TRUE /\ seen' = TRUE
    /\ UNCHANGED <<exec, nonce, fresh, refused, turns, restarts, pres, lostWrite, oldOverNew>>

\* stream_tick.rs:663: the reader's 30 s "working" hook (normalized to turn_active).
Heartbeat ==
    /\ UNCHANGED mirrorVars
    /\ bridge = "alive" /\ ~(ReaderStops /\ lost) /\ ReaderWrite("turn_active")
    /\ UNCHANGED <<exec, bridge, refused, turns, restarts, pres, phase, lost, seen>>

\* post_loop_finalize.rs:450 TURN_ACTIVE once the reader's loop ends.
BridgeExit ==
    /\ UNCHANGED mirrorVars
    /\ bridge = "exiting" /\ bridge' = "final" /\ ReaderWrite("turn_active")
    /\ UNCHANGED <<exec, refused, turns, restarts, pres, phase, lost, seen>>

\* completion_postlude.rs:211 terminal IDLE under the turn's nonce, or skipped when its
\* channel-effect/status-panel conditions fail.
BridgeFinal ==
    /\ UNCHANGED mirrorVars
    /\ bridge = "final" /\ bridge' = "gone"
    /\ \/ nonce = 1 /\ Write("idle", 0)
       \/ UNCHANGED <<row, nonce, fresh, ended>>
    /\ UNCHANGED <<exec, refused, turns, restarts, pres, phase, readerVars>>

\* STALE_TURN_GRACE passes only while no accepted heartbeat lands; a running new turn's own
\* reader keeps its row fresh.
StaleTick ==
    /\ UNCHANGED mirrorVars
    /\ fresh /\ ~(bridge = "alive" /\ ~(ReaderStops /\ lost) /\ ~Blocked("turn_active", 0))
    /\ ~(nonce = 2 /\ pres = "busy")
    /\ fresh' = FALSE
    /\ UNCHANGED <<exec, row, nonce, bridge, ended, refused, turns, restarts, pres, phase, readerVars>>

\* stale_turn_reconciler.rs:699/766: no dispatch, stale heartbeat, no tmux pane -> idle.
Sweep ==
    /\ UNCHANGED mirrorVars
    /\ row = "turn_active" /\ ~fresh /\ row' = "idle"
    /\ ended' = (ended \/ exec = "retired")
    /\ UNCHANGED <<exec, nonce, fresh, bridge, refused, turns, restarts, pres, phase, readerVars>>

\* A new incarnation's Pending record (hosted_execution.rs:407 install_pending_pg).
Install ==
    /\ UNCHANGED mirrorVars
    /\ NewTurns > 0 /\ phase = "done" /\ exec = "retired" /\ exec' = "pending"
    /\ UNCHANGED <<row, nonce, fresh, bridge, ended, refused, turns, restarts, pres, phase, readerVars>>

\* adk_session.rs:252 / session_locator.rs:429 turn start under a new nonce, before or after Install.
NewTurn ==
    /\ UNCHANGED originalMirror
    /\ manualMirror' = SuccessorMirror
    /\ phase = "done" /\ turns < NewTurns /\ turns' = turns + 1
    /\ refused' = (refused \/ Blocked("turn_active", 2)) /\ Write("turn_active", 2)
    /\ pres' = "busy"
    /\ UNCHANGED <<exec, bridge, restarts, phase, readerVars>>

\* The new turn's own terminal IDLE under nonce 2.
NewTurnEnd ==
    /\ UNCHANGED mirrorVars
    /\ nonce = 2 /\ row = "turn_active" /\ pres = "busy" /\ pres' = "idle"
    /\ Write("idle", 0)
    /\ UNCHANGED <<exec, bridge, refused, turns, restarts, phase, readerVars>>

\* dcserver restart: the reader dies with the process; the inflight row the cancel removed is not
\* restored, so boot posts no status for the retired turn.
Restart ==
    /\ UNCHANGED mirrorVars
    /\ phase = "done" /\ restarts < Restarts /\ restarts' = restarts + 1 /\ bridge' = "gone"
    /\ UNCHANGED <<exec, row, nonce, fresh, ended, refused, turns, pres, phase, readerVars>>

\* turn_presence/activity.rs:733-735: an open transcript quiet for STALE_OPEN_AFTER leaves busy.
PresenceStale ==
    /\ UNCHANGED mirrorVars
    /\ pres = "busy" /\ exec # "bound" /\ nonce = 1 /\ pres' = "unknown"
    /\ UNCHANGED <<exec, row, nonce, fresh, bridge, ended, refused, turns, restarts, phase, readerVars>>

CanEvict(m) == IF ManualCleanup THEN Owns(m) ELSE m = RetiringMirror

ManualRetire ==
    /\ Path = "manual" /\ phase = "run"
    /\ exec' = "retired" /\ phase' = "done" /\ lost' = TRUE /\ seen' = TRUE
    /\ manualMirror' = IF CanEvict(manualMirror) THEN NoMirror ELSE manualMirror
    /\ UNCHANGED <<row, nonce, fresh, bridge, ended, refused, turns, restarts, pres,
                   lostWrite, oldOverNew, originalMirror>>

Next ==
    \/ ManualRetire \/ Retire \/ ForcePostlude \/ LiveEnd \/ Heartbeat \/ BridgeExit \/ BridgeFinal
    \/ StaleTick \/ Sweep \/ Install \/ NewTurn \/ NewTurnEnd \/ Restart \/ PresenceStale
    \/ NextPreflight \/ ToolUse

Fair ==
    /\ WF_vars(ManualRetire)
    /\ WF_vars(Retire) /\ WF_vars(ForcePostlude) /\ WF_vars(LiveEnd) /\ WF_vars(Heartbeat)
    /\ WF_vars(BridgeExit) /\ WF_vars(BridgeFinal) /\ WF_vars(StaleTick) /\ WF_vars(Sweep)
    /\ WF_vars(NewTurnEnd) /\ WF_vars(PresenceStale) /\ WF_vars(Restart) /\ WF_vars(NextPreflight)

Spec == Init /\ [][Next]_vars /\ Fair

\* The retired turn's row, once ended, never reads as an active turn of that turn again.
NoRevival == ~(ended /\ row = "turn_active" /\ nonce = 1)
\* Once the cancel or row end finished, the cancel selection (status = 'turn_active') skips the
\* retired turn's row.
EndedTurnNotSelectable == (phase = "done" /\ nonce = 1) => row # "turn_active"

OwnedMirrorCleared ==
    (phase = "done" /\ turns = 0 /\ originalMirror \in OwnedMirrors) => manualMirror = NoMirror
OtherMirrorsPreserved ==
    (turns = 0 /\ originalMirror \notin OwnedMirrors) => manualMirror = originalMirror
\* A turn start under a new nonce is never refused.
NewTurnNotRefused == ~refused
\* The reader whose guarded save read its inflight row as gone never writes the session row again.
LostReaderNeverWrites == ~lostWrite
\* The retired turn's reader never overwrites the new incarnation turn's row.
NewTurnRowNotOverwritten ==
    /\ ~oldOverNew
    /\ (turns > 0 => manualMirror = SuccessorMirror)

RowSettles == <>[](row \in Ended)
PresenceLeavesBusy == (exec = "retired" /\ nonce = 1) ~> (pres # "busy")
====
