//! #5188 (R2): settle the state a Claude SESSION ROTATION leaves behind.
//!
//! When `/clear` (or any continuation cutover) moves the pane onto a new
//! transcript JSONL, the old file is frozen forever. An inflight row still bound
//! to that file is therefore **structurally** unfinalizable: no byte will ever
//! arrive to carry a terminal, so `tui_direct_pending_start` reads `FOREIGN prior
//! inflight is still live` on every later turn, burns its escalation budget, and
//! aborts — permanently, for as long as the pane lives. Cancel does not fix it
//! and neither does `reattach_watcher`: reattaching a watcher to a dead file just
//! re-reads nothing.
//!
//! ## The real risk is the OTHER direction
//! Chasing the rotation eagerly is how you lose data. At the instant the hook
//! reports the new session id, the pre-rotation tail may still owe Discord bytes
//! that were written to the old transcript BEFORE it froze — a genuine answer to
//! a genuine turn. Settling then would discard it. So the plan is ordered:
//! **drain the frozen transcript first, rotate second**, and only give up on the
//! drain once the delivery frontier has provably stopped advancing.
//!
//! [`plan_claude_session_rotation`] is the whole decision and is pure; the apply
//! side below only executes it.

use super::*;

/// How many consecutive drain observations may pass with a frozen delivery
/// frontier before the pre-rotation tail is declared dead and the pinned inflight
/// is settled anyway.
///
/// Consumed by the ~500ms Claude idle poll, so this is a several-second grace —
/// long enough for a tail that is genuinely mid-drain to show progress, short
/// enough that a channel is never wedged for a human-noticeable time. The bound
/// matters: without it a tail that died mid-drain would hold the rotation record
/// (and the channel) forever, which is the very failure being fixed.
pub(in crate::services::discord) const ROTATION_DRAIN_STALL_POLLS: u32 = 20;

/// Everything [`plan_claude_session_rotation`] needs, captured by the caller so
/// the decision itself touches no clock, filesystem, or Discord state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::services::discord) struct ClaudeRotationView {
    /// Size of the frozen, pre-rotation transcript.
    pub old_transcript_len: u64,
    /// How far delivery has consumed that transcript.
    pub delivered_frontier: u64,
    /// An inflight row exists for the pane AND is bound to the frozen transcript.
    /// A row bound to some other file is somebody else's problem and is left
    /// strictly alone.
    pub inflight_bound_to_old_transcript: bool,
    /// The pinned row already committed its terminal delivery, so nothing is owed
    /// from the frozen transcript regardless of the byte counts.
    pub inflight_terminal_committed: bool,
    /// Consecutive drain observations without frontier progress.
    pub polls_without_drain_progress: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::services::discord) enum ClaudeRotationPlan {
    /// The frozen transcript still holds undelivered bytes for a live inflight
    /// and the tail is still moving. Deliver those FIRST — do not settle, do not
    /// drop the rotation record, re-evaluate on the next poll.
    DrainOldTranscriptFirst { undelivered_bytes: u64 },
    /// An inflight is pinned to the frozen transcript with nothing left owed (or
    /// with a tail that has provably stopped). It can never receive a terminal,
    /// so settle it and release the channel.
    SettleStaleInflight,
    /// No inflight is pinned to the frozen transcript, so the record is retired. This
    /// checks neither that a feeder moved to the new transcript nor any delivery.
    RebindOnly,
}

/// Decide what a rotation still owes. Pure.
pub(in crate::services::discord) fn plan_claude_session_rotation(
    view: ClaudeRotationView,
) -> ClaudeRotationPlan {
    if !view.inflight_bound_to_old_transcript {
        return ClaudeRotationPlan::RebindOnly;
    }
    let undelivered_bytes = view
        .old_transcript_len
        .saturating_sub(view.delivered_frontier);
    // The drain-first guard. Removing it turns this fix into a data-loss bug:
    // a live turn's answer, already written to the transcript that `/clear` then
    // froze, would be thrown away in order to chase the new session faster.
    if undelivered_bytes > 0
        && !view.inflight_terminal_committed
        && view.polls_without_drain_progress < ROTATION_DRAIN_STALL_POLLS
    {
        return ClaudeRotationPlan::DrainOldTranscriptFirst { undelivered_bytes };
    }
    ClaudeRotationPlan::SettleStaleInflight
}

/// Finalize context for the rotation settle: clear the unfinalizable row and let
/// the queue kick, but do not run completion cleanup (there is no completion to
/// clean up — the transcript that would have carried it is frozen).
#[cfg(unix)]
fn rotation_settle_finalize_context() -> super::super::turn_finalizer::FinalizeContext {
    super::super::turn_finalizer::FinalizeContext {
        clear_inflight: true,
        allow_completion_cleanup: false,
        kickoff_queue: true,
        expected_idempotent_guard_miss: false,
    }
}

/// Per-tick pass: execute the plan for every pane with an unsettled rotation.
///
/// Called from the Claude idle relay loop, which already runs on a ~500ms tick
/// and is the loop that a wedged channel starves. Cheap when there is nothing to
/// do (the ledger is an empty in-memory map).
#[cfg(unix)]
pub(in crate::services::discord) async fn settle_claude_session_rotations(
    shared: &Arc<SharedData>,
) {
    for rotation in crate::services::tui_prompt_dedupe::pending_claude_session_rotations() {
        settle_one_claude_session_rotation(shared, &rotation).await;
    }
}

#[cfg(unix)]
async fn settle_one_claude_session_rotation(
    shared: &Arc<SharedData>,
    rotation: &crate::services::tui_prompt_dedupe::ClaudeSessionRotation,
) {
    let Some(channel_id) = owner_channel_for_tmux_session(
        shared,
        &ProviderKind::Claude,
        &rotation.tmux_session_name,
        RelayEmissionKind::Poll,
    ) else {
        // No authoritative owner channel: nothing can be settled or delivered for
        // this pane yet. Keep the record — the binding half of the rotation (R1)
        // is already in force and a later poll may resolve the channel.
        follow_herdr_rotation_selector(shared, rotation).await;
        return;
    };

    settle_owned_claude_session_rotation(shared, channel_id, rotation).await;
}

#[cfg(unix)]
async fn settle_owned_claude_session_rotation(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    rotation: &crate::services::tui_prompt_dedupe::ClaudeSessionRotation,
) {
    let inflight =
        super::super::inflight::load_inflight_state(&ProviderKind::Claude, channel_id.get());
    let inflight_bound_to_old_transcript = inflight.as_ref().is_some_and(|state| {
        state.output_path.as_deref().map(str::trim) == Some(rotation.old_output_path.trim())
    });
    let delivered_frontier = inflight
        .as_ref()
        .map(|state| state.last_offset.max(rotation.old_last_offset))
        .unwrap_or(rotation.old_last_offset);
    let old_transcript_len = std::fs::metadata(&rotation.old_output_path)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    // Fold this observation into the ledger BEFORE planning, so the stall counter
    // the plan reads reflects the frontier we just measured.
    let polls_without_drain_progress = if inflight_bound_to_old_transcript {
        crate::services::tui_prompt_dedupe::record_rotation_drain_progress(
            &rotation.tmux_session_name,
            delivered_frontier,
        )
    } else {
        0
    };

    let view = ClaudeRotationView {
        old_transcript_len,
        delivered_frontier,
        inflight_bound_to_old_transcript,
        inflight_terminal_committed: inflight
            .as_ref()
            .is_some_and(|state| state.terminal_delivery_committed),
        polls_without_drain_progress,
    };

    match plan_claude_session_rotation(view) {
        ClaudeRotationPlan::DrainOldTranscriptFirst { undelivered_bytes } => {
            tracing::debug!(
                provider = "claude",
                channel_id = channel_id.get(),
                tmux_session_name = %rotation.tmux_session_name,
                old_transcript_path = %rotation.old_output_path,
                new_transcript_path = %rotation.new_output_path,
                undelivered_bytes,
                delivered_frontier,
                polls_without_drain_progress,
                "#5188: holding Claude session rotation; the pre-rotation transcript still owes \
                 undelivered bytes to the live turn — delivering those before settling"
            );
        }
        ClaudeRotationPlan::SettleStaleInflight => {
            // #5188 (R4): whatever the frozen transcript still held past the
            // delivery frontier is about to be abandoned. Carry the count into
            // the settle log so a drain that ran out of patience is
            // distinguishable from one that finished, and so the size of what
            // was dropped is on the record instead of being inferred.
            let undelivered_bytes = old_transcript_len.saturating_sub(delivered_frontier);
            // The selector moves before the settle can release the channel's queue to a next turn.
            let followed = follow_rotation_selector(shared, channel_id, rotation).await;
            if matches!(followed, Followed::Busy) {
                return;
            }
            let settled =
                submit_rotation_settle(shared, channel_id, rotation, undelivered_bytes, view).await;
            if settled && matches!(followed, Followed::Done) {
                crate::services::tui_prompt_dedupe::clear_claude_session_rotation(
                    &rotation.tmux_session_name,
                );
            }
        }
        ClaudeRotationPlan::RebindOnly => {
            if !matches!(
                follow_rotation_selector(shared, channel_id, rotation).await,
                Followed::Done
            ) {
                return;
            }
            tracing::info!(
                provider = "claude",
                channel_id = channel_id.get(),
                tmux_session_name = %rotation.tmux_session_name,
                old_session_id = rotation.old_session_id.as_deref().unwrap_or(""),
                new_session_id = %rotation.new_session_id,
                old_transcript_path = %rotation.old_output_path,
                new_transcript_path = %rotation.new_output_path,
                "#5188: retired Claude session rotation record; no inflight is pinned to the \
                 frozen transcript (feeder switch and delivery not verified here)"
            );
            crate::services::tui_prompt_dedupe::clear_claude_session_rotation(
                &rotation.tmux_session_name,
            );
        }
    }
}

/// #5213: the drain observation the settle WARN must report. The ledger fold runs
/// BEFORE the plan, so `rotation` — captured at the top of the poll — is one
/// observation stale here and logged 19 for the very poll whose 20 tripped
/// `ROTATION_DRAIN_STALL_POLLS`. `view` carries the post-fold pair the decision
/// consumed. Reporting only: no threshold, plan, or control flow reads this.
#[cfg(unix)]
fn settle_warn_drain_observation(
    rotation: &crate::services::tui_prompt_dedupe::ClaudeSessionRotation,
    view: ClaudeRotationView,
) -> (u64, u32) {
    (
        rotation
            .observed_drain_frontier
            .max(view.delivered_frontier),
        view.polls_without_drain_progress,
    )
}

/// Settle the inflight pinned to the frozen transcript.
///
/// Re-reads the row under the identity it is about to finalize and re-checks the
/// pin: this runs on a poll loop, so between planning and acting the row may have
/// been replaced by a legitimate successor bound to the NEW transcript, which
/// must never be finalized here.
#[cfg(unix)]
async fn submit_rotation_settle(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    rotation: &crate::services::tui_prompt_dedupe::ClaudeSessionRotation,
    undelivered_bytes: u64,
    view: ClaudeRotationView,
) -> bool {
    let Some(state) =
        super::super::inflight::load_inflight_state(&ProviderKind::Claude, channel_id.get())
    else {
        return true;
    };
    if state.output_path.as_deref().map(str::trim) != Some(rotation.old_output_path.trim()) {
        // A successor row already owns the slot on the new transcript. The
        // rotation is propagated; leave the successor strictly alone.
        return true;
    }
    let finalizer_turn_id = state.effective_finalizer_turn_id();
    if finalizer_turn_id == 0 {
        tracing::warn!(
            provider = "claude",
            channel_id = channel_id.get(),
            tmux_session_name = %rotation.tmux_session_name,
            old_transcript_path = %rotation.old_output_path,
            "#5188: inflight pinned to a frozen Claude transcript has no finalizer turn id; \
             cannot settle it through the finalizer"
        );
        return false;
    }
    let (observed_drain_frontier, polls_without_drain_progress) =
        settle_warn_drain_observation(rotation, view);
    let identity = super::super::inflight::InflightTurnIdentity::from_state(&state);
    let _ = shared
        .turn_finalizer
        .submit_terminal_with_claim_snapshot(
            super::super::turn_finalizer::TurnKey::new(
                channel_id,
                finalizer_turn_id,
                shared.restart.current_generation,
            ),
            ProviderKind::Claude,
            super::super::turn_finalizer::TerminalEvent::Complete,
            rotation_settle_finalize_context(),
            Some(super::super::turn_finalizer::SyntheticClaimSnapshot::from_row(&state)),
            shared.clone(),
        )
        .await;

    let gone_or_changed =
        !super::super::inflight::load_inflight_state(&ProviderKind::Claude, channel_id.get())
            .is_some_and(|current| {
                identity == super::super::inflight::InflightTurnIdentity::from_state(&current)
                    && current.effective_finalizer_turn_id() == finalizer_turn_id
            });
    tracing::warn!(
        provider = "claude",
        channel_id = channel_id.get(),
        tmux_session_name = %rotation.tmux_session_name,
        finalizer_turn_id,
        old_session_id = rotation.old_session_id.as_deref().unwrap_or(""),
        new_session_id = %rotation.new_session_id,
        old_transcript_path = %rotation.old_output_path,
        new_transcript_path = %rotation.new_output_path,
        gone_or_changed,
        undelivered_bytes,
        observed_drain_frontier,
        polls_without_drain_progress,
        "#5188: settled the inflight pinned to a frozen Claude transcript after a session \
         rotation; it could never have received a terminal (the file it waited on stopped \
         growing), so the channel would otherwise have aborted every later turn. \
         undelivered_bytes>0 means the pre-rotation tail stopped advancing before it drained \
         and that many bytes of the frozen transcript were abandoned"
    );
    gone_or_changed
}

#[cfg(unix)]
#[path = "session_rotation_settle/selector.rs"]
mod selector;
#[cfg(unix)]
pub(in crate::services::discord) use selector::follow_pending_rotation_selector;
#[cfg(unix)]
use selector::{Followed, follow_herdr_rotation_selector, follow_rotation_selector};

#[cfg(all(test, unix))]
#[path = "session_rotation_settle/selector_tests.rs"]
mod selector_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn view() -> ClaudeRotationView {
        ClaudeRotationView {
            old_transcript_len: 0,
            delivered_frontier: 0,
            inflight_bound_to_old_transcript: false,
            inflight_terminal_committed: false,
            polls_without_drain_progress: 0,
        }
    }

    #[cfg(unix)]
    fn binding(
        path: &std::path::Path,
        session_id: &str,
    ) -> crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
        crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some(session_id.to_string()),
            last_offset: 0,
            relay_last_offset: None,
        }
    }

    // The drain wait must be BOUNDED: a tail that died mid-drain must not hold the
    // channel forever, which would just re-create the wedge under a new name.
    #[test]
    fn a_stalled_drain_gives_up_and_settles_at_the_bound() {
        use ClaudeRotationPlan::{DrainOldTranscriptFirst, RebindOnly, SettleStaleInflight};

        let pinned = ClaudeRotationView {
            old_transcript_len: 8192,
            delivered_frontier: 1024,
            inflight_bound_to_old_transcript: true,
            ..view()
        };
        let drain = || DrainOldTranscriptFirst {
            undelivered_bytes: 7168,
        };
        for (case, input, expected) in [
            (
                "unpinned",
                ClaudeRotationView {
                    old_transcript_len: 4096,
                    ..view()
                },
                RebindOnly,
            ),
            ("undelivered", pinned, drain()),
            (
                "fully drained",
                ClaudeRotationView {
                    delivered_frontier: 8192,
                    ..pinned
                },
                SettleStaleInflight,
            ),
            (
                "terminal committed",
                ClaudeRotationView {
                    delivered_frontier: 0,
                    inflight_terminal_committed: true,
                    ..pinned
                },
                SettleStaleInflight,
            ),
            (
                "one poll below the stall bound",
                ClaudeRotationView {
                    polls_without_drain_progress: ROTATION_DRAIN_STALL_POLLS - 1,
                    ..pinned
                },
                drain(),
            ),
            (
                "at the stall bound",
                ClaudeRotationView {
                    polls_without_drain_progress: ROTATION_DRAIN_STALL_POLLS,
                    ..pinned
                },
                SettleStaleInflight,
            ),
        ] {
            assert_eq!(plan_claude_session_rotation(input), expected, "{case}");
        }
    }

    /// #5213: the settle WARN must carry the drain observation the settle
    /// DECISION read, not the pre-fold record that logs 19 for a 20-poll trip.
    #[cfg(unix)]
    #[test]
    fn the_settle_warn_reports_the_post_fold_drain_observation() {
        // Synthetic pair, not one real fold: `record_rotation_drain_progress`
        // (tui_prompt_dedupe/session_rotation.rs:262) zeroes the counter whenever
        // the frontier advances, so 512 -> 1024 cannot coexist with a counter left
        // at the stall bound. That impossible-in-one-fold shape is the point: it is
        // what proves the two outputs are chosen independently -- frontier from the
        // record's running max, counter from the post-fold view.
        let pre_fold = crate::services::tui_prompt_dedupe::ClaudeSessionRotation {
            tmux_session_name: "pane-5213".to_string(),
            old_session_id: Some("4648aa76".to_string()),
            old_output_path: "/tmp/4648aa76.jsonl".to_string(),
            old_last_offset: 1024,
            new_session_id: "67f48e65".to_string(),
            new_output_path: "/tmp/67f48e65.jsonl".to_string(),
            observed_drain_frontier: 512,
            polls_without_drain_progress: ROTATION_DRAIN_STALL_POLLS - 1,
            selector_followed: false,
            left_session_ids: Vec::new(),
        };
        let post_fold = ClaudeRotationView {
            old_transcript_len: 8192,
            delivered_frontier: 1024,
            inflight_bound_to_old_transcript: true,
            polls_without_drain_progress: ROTATION_DRAIN_STALL_POLLS,
            ..view()
        };
        assert_eq!(
            plan_claude_session_rotation(post_fold),
            ClaudeRotationPlan::SettleStaleInflight,
            "the fixture must be the poll that actually trips the stall bound"
        );
        assert_eq!(
            settle_warn_drain_observation(&pre_fold, post_fold),
            (1024, ROTATION_DRAIN_STALL_POLLS),
            "the WARN must report the counter the settle decision read"
        );
    }
}
