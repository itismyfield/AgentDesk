//! #1446 stall-deadlock recovery — shared post-clear bookkeeping.
//!
//! The stall watchdog's force-clean path (`health::run_stall_watchdog_pass`)
//! calls `mailbox_clear_channel` on a channel whose original
//! turn task has already died. `mailbox_clear_channel` returns the
//! orphaned `cancel_token` in `ClearChannelResult.removed_token`, but the
//! normal turn-finish lifecycle (`finalize_turn_state` →
//! `cancel_active_token` → saturating `global_active` decrement) was never run,
//! so without this helper:
//!   - `global_active` stays > 0 forever, blocking deferred-restart
//!     drain (`/api/restart-deferred`) and confusing health-status
//!     reporters that key off active-turn count;
//!   - any leftover child process / tmux session attached to the orphaned
//!     token keeps running outside the mailbox where no watchdog can
//!     reach it.
//!
//! `finalize_orphaned_clear` mirrors the
//! `placeholder_sweeper::finalize_abandoned_mailbox` cleanup pattern so
//! both stall-recovery layers honour the same global-counter invariants
//! as every other turn-end path in the system.

use std::sync::Arc;

use poise::serenity_prelude as serenity;

use super::SharedData;
use crate::services::provider::CancelToken;

/// Saturating decrement of `shared.restart.global_active`. The naive
/// `fetch_sub(1)` can wrap `0 → usize::MAX` when the counter was never
/// incremented for this turn — `reregister_active_turn_from_inflight`
/// re-creates a mailbox cancel token after a dcserver restart without
/// touching `global_active` because the parent counter was already lost
/// with the previous process. A wrapped counter convinces health /
/// deferred-restart that an active turn exists forever.
fn saturating_decrement_global_active(shared: &SharedData) -> bool {
    super::saturating_decrement_global_active(shared)
}

/// Finalize the bookkeeping that `mailbox_clear_channel` does **not**
/// perform on its own when the original turn task is already dead.
///
/// Specifically, when `removed_token` is `Some(token)`:
///   1. Cancel the orphaned `CancelToken` so any leftover child process
///      / tmux session keyed off it is torn down (mirrors what the
///      normal `finish_turn` → `cancel_active_token` path would have
///      done). We use `CleanupSession` policy so the tmux session is
///      removed too, matching the stall-recovery contract that no
///      orphaned tmux outlives a force-clean.
///   2. Decrement `global_active` so deferred-restart drains and health
///      reporters do not see a phantom active turn.
///
/// `removed_token == None` means the mailbox was already idle — no
/// bookkeeping is required and the helper is a no-op.
///
/// `reason` is purely diagnostic; it is passed through to
/// `cancel_active_token` for log attribution.
macro_rules! __upper_host_vis_58 {
    ($v58_0:vis) => {
$v58_0 fn finalize_orphaned_clear(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    removed_token: Option<Arc<CancelToken>>,
    reason: &'static str,
) {
    let Some(token) = removed_token else {
        return;
    };
    super::turn_bridge::cancel_active_token(
        &token,
        crate::domain::tmux_cleanup::TmuxCleanupPolicy::CleanupSession {
            termination_reason_code: Some(reason),
        },
        reason,
    );
    let counter_decremented = saturating_decrement_global_active(shared);
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(
        "  [{ts}] 🔄 stall-recovery: finalized orphaned clear for channel {} (reason={}, global_active_decremented={})",
        channel_id,
        reason,
        counter_decremented
    );
}
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_58!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_58!(pub(super));

/// Finalize an orphaned mailbox clear without terminating any tmux session.
///
/// Relay recovery uses this for bounded auto-heal paths where the safe action
/// is to release local mailbox/global-active bookkeeping only. This preserves
/// the explicit invariant that recovery auto-heal never kills `AgentDesk-*`
/// tmux sessions.
pub(super) fn finalize_orphaned_clear_preserve_session(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    removed_token: Option<Arc<CancelToken>>,
    reason: &'static str,
) {
    let Some(token) = removed_token else {
        return;
    };
    super::turn_bridge::cancel_active_token(
        &token,
        crate::domain::tmux_cleanup::TmuxCleanupPolicy::PreserveSession,
        reason,
    );
    let counter_decremented = saturating_decrement_global_active(shared);
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(
        "  [{ts}] 🔄 stall-recovery: finalized orphaned clear preserving tmux for channel {} (reason={}, global_active_decremented={})",
        channel_id,
        reason,
        counter_decremented
    );
}

#[cfg(test)]
mod ke_queue_tests;
#[cfg(all(test, unix))]
mod ke_queue_unix_tests;
