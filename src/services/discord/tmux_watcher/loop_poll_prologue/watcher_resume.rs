//! #5943: how a queued `resume_offset` resolves into the watcher's next read
//! position, its duplicate-relay floor, and its `terminal_delivery_observed`
//! latch.
//!
//! Three producers write `TmuxWatcherHandle::resume_offset` with different
//! intents: `turn_bridge::finalize_epilogue::resume_pinned_watcher` hands the
//! watcher forward after the bridge DELIVERED a turn, the turn-start handoff in
//! `turn_bridge::runtime_handoff_loop` seeds a NEW turn (clearing
//! `turn_delivered` itself), and `health::relay_auto_heal`'s redrive asks a live
//! watcher to re-read an UNDELIVERED backlog of the turn already in flight.
//!
//! Only the redrive can name a point BEHIND what this watcher has already read,
//! and since #5943 it no longer clears `turn_delivered` on its way past — so at
//! a backward resume that marker still holds an EARLIER turn's delivery.
//!
//! This is its own module because both candidate homes
//! (`loop_poll_prologue.rs`, `liveness.rs`) sit exactly at their 700-line
//! namespace cap, and a cap is not the thing to raise. It hangs off
//! `loop_poll_prologue` rather than the watcher root because `tmux_watcher.rs`
//! is a registered giant (`scripts/giant_file_registry.toml`, #4712) whose
//! production line count may not grow — `giant_file_progress.py` fails the PR
//! for a single added line, and that number is not the thing to raise either.

pub struct WatcherResumeOutcome {
    pub(in crate::services::discord) terminal_delivery_observed: bool,
    pub last_relayed_offset: Option<u64>,
}

/// Resolve a queued resume point.
///
/// **The floor rule is unchanged from before #5943** and is deliberately left
/// alone: when the bridge delivered the turn, the floor is pinned at the resume
/// point itself, otherwise it is dropped. Pinning it AT the resume point is what
/// keeps `pre_emit_guard`'s duplicate-relay branch unreachable from here — that
/// branch fires on `data_start_offset < last_relayed_offset`, the caller assigns
/// `data_start_offset = current_offset = requested_offset`, and the two are
/// equal by construction. It matters because the branch is not a trim of the
/// already-relayed prefix: it suppresses the WHOLE batch, deletes the
/// placeholder and discards the pending buffer. Carrying a HIGHER pre-existing
/// floor past a rewind — as an earlier attempt at #5943 did — is what turns this
/// path into silent loss of everything between that floor and EOF.
///
/// **The latch rule is the #5943 change.** `terminal_delivery_observed` is
/// STICKY: `tmux_watcher` initialises it to `false` once per dispatch and
/// nothing resets it. It reaches
/// `watchers::lifecycle::liveness::tmux_death_should_attempt_restart_handoff`,
/// whose `!terminal_delivery_observed` requirement is the ONLY user-facing
/// signal for an abnormal mid-turn pane crash. So a marker latched past its own
/// turn does not merely mis-report one death — it retires that signal for the
/// whole remaining life of the watcher. A BACKWARD resume re-opens the current
/// turn rather than retiring one, so its marker is stale and must not latch.
/// Nothing current is lost by declining: every watcher-observed death site ORs
/// the LIVE `turn_delivered` in for itself, so a marker still set when the pane
/// dies is still seen.
pub fn watcher_resume_outcome(
    terminal_delivery_observed: bool,
    bridge_delivered_turn: bool,
    requested_offset: u64,
    read_offset: u64,
) -> WatcherResumeOutcome {
    let rewinds_read_position = requested_offset < read_offset;
    WatcherResumeOutcome {
        terminal_delivery_observed: super::watcher_lifecycle_terminal_delivery_observed(
            terminal_delivery_observed,
            bridge_delivered_turn && !rewinds_read_position,
        ),
        last_relayed_offset: bridge_delivered_turn.then_some(requested_offset),
    }
}
