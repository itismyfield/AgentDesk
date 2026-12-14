//! Reclaims a completed watcher's idle row after terminal delivery and receipt settlement.

use super::super::carried_turn_close::{
    ODeliveryError, commit_receipt, input_delivered_since, o_delivered_through,
};
use super::*;
use crate::services::discord::inflight::{self, GuardedClearOutcome, InflightTurnState};
use crate::services::discord::outbound::{completed_turn_ledger::o_pending, delivery_record};
use crate::services::discord::relay_coord::SettledTerminal;
use crate::services::discord::turn_presence::activity::{ClosedBoundary, reading_now};

/// Some(false) keeps a recognized completion out of the empty-orphan branch.
pub(super) async fn clear(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    snapshot: &WatcherStateSnapshot,
) -> Option<bool> {
    if !snapshot.attached
        || snapshot.desynced
        || !snapshot.inflight_state_present
        || snapshot.tmux_session_alive != Some(true)
        || snapshot.watcher_owner_channel_id != Some(channel.get())
        || snapshot.mailbox_active_user_msg_id.is_some()
        || snapshot.relay_health.mailbox_has_cancel_token
    {
        return None;
    }
    let session = snapshot.tmux_session.as_deref()?;
    let transition = shared
        .session_transition_locks
        .lock(channel)
        .try_lock_owned()
        .ok()?;
    let row = inflight::load_inflight_state_read_only(provider, channel.get())?;
    let path = std::path::Path::new(row.output_path.as_deref()?);
    let generation = delivery_record::current_generation_mtime_ns(session);
    if row.provider_kind().as_ref() != Some(provider)
        || row.tmux_session_name.as_deref() != Some(session)
        || row.turn_nonce.as_deref().is_none_or(str::is_empty)
        || row.rebind_origin
        || !row.watchdog_may_settle_restart()
        || generation == 0
        || !idle_watcher(shared, channel, session, path).await
    {
        return None;
    }
    let coord = shared.tmux_relay_coord(channel);
    let reset = coord.frontier_token().reset_incarnation;
    let end = reading_now(shared, provider, channel)
        .await
        .closed_boundary()
        .ok()?
        .clone();
    let range = completed_range(&row, &end, generation)?;
    if input_delivered_since(provider, channel, &end) {
        return Some(false);
    }
    let o_owned = binding_stall::o_owns(channel.get());
    // An empty reply without positive delivery evidence still belongs to the age-gated orphan path.
    let pending_body = (!row.full_response.trim().is_empty()).then_some(false);
    if o_owned {
        match o_delivered_through(channel, path, range.1).await {
            Ok(()) => {}
            Err(ODeliveryError::Pending(_)) => return Some(false),
            Err(ODeliveryError::Unknown(_)) => return pending_body,
        }
    } else {
        let covered = delivery_record::read_record(provider, channel.get())
            .and_then(|record| record.delivered_frontier)
            .is_some_and(|frontier| {
                frontier.generation_mtime_ns == generation
                    && frontier.range.0 < range.1
                    && (range.1..=end.through).contains(&frontier.range.1)
                    && frontier
                        .panel_channel_id
                        .is_none_or(|owner| owner == channel.get())
            });
        if row.response_sent_offset != row.full_response.len() || !covered {
            return pending_body;
        }
    }
    let cleared = async {
        let project_view = if o_owned && !end.aborted {
            o_pending::capture_before_archive(
                provider,
                &row,
                Some((&end.source, end.file, range, &end.session)),
            )
            .await
            .ok()?
        } else {
            false
        };
        commit_receipt(shared, provider, &row, end.aborted, false)
            .await
            .ok()?;
        if reading_now(shared, provider, channel)
            .await
            .closed_boundary()
            .ok()?
            != &end
            || !idle_watcher(shared, channel, session, path).await
            || input_delivered_since(provider, channel, &end)
            || delivery_record::current_generation_mtime_ns(session) != generation
            || binding_stall::o_owns(channel.get()) != o_owned
            || completed_range(&row, &end, generation) != Some(range)
        {
            return None;
        }
        // The planner admits its emission slot under the same mutex. It either owns the row
        // during this pass or sees the settled range before claiming the slot.
        let mut settled = coord
            .settled_terminal
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let current = coord.frontier_token();
        if current.reset_incarnation != reset || coord.relay_slot.load(Ordering::Acquire) != 0 {
            return None;
        }
        let source_guard = shared.acquire_relay_frontier_mutation(channel, current)?;
        let outcome = if row.hosted_execution_nonce.is_some() {
            GuardedClearOutcome::for_native_snapshot_with_detail(provider, &row, true).0
        } else {
            inflight::clear_inflight_state_for_snapshot(provider, &row)
        };
        if outcome != GuardedClearOutcome::Cleared {
            return None;
        }
        *settled = Some(SettledTerminal {
            session: session.to_owned(),
            file: end.file,
            epoch: (generation, reset),
            range,
        });
        drop(settled);
        drop(source_guard);
        drop(transition);
        if project_view {
            o_pending::schedule_projection(shared, provider, channel.get());
        }
        tracing::info!(
            provider = provider.as_str(),
            channel_id = channel.get(),
            user_msg_id = row.user_msg_id,
            terminal_end = range.1,
            "watchdog cleared delivered idle inflight row"
        );
        discord::queue_io::input_owner::closed::closed(
            shared,
            provider,
            channel,
            "completed_idle_row",
        );
        Some(())
    }
    .await;
    Some(cleared.is_some())
}

async fn idle_watcher(
    shared: &SharedData,
    channel: ChannelId,
    session: &str,
    path: &std::path::Path,
) -> bool {
    let mailbox = discord::mailbox_snapshot(shared, channel).await;
    mailbox.cancel_token.is_none()
        && mailbox.active_user_message_id.is_none()
        && shared.tmux_watchers.owner_channel_for_tmux_session(session) == Some(channel)
        && shared.tmux_watchers.get(&channel).is_some_and(|handle| {
            handle.tmux_session_name == session
                && std::path::Path::new(&handle.output_path) == path
                && !handle.heartbeat_stale()
                && !handle.cancel.load(Ordering::Acquire)
                && !handle.paused.load(Ordering::Acquire)
        })
}

fn completed_range(
    row: &InflightTurnState,
    end: &ClosedBoundary,
    generation: i64,
) -> Option<(u64, u64)> {
    let (opener, closed) = end.range?;
    let start = row.turn_start_offset?;
    let typed = row.tui_terminal_source_file_identity == Some(end.file)
        && row.tui_terminal_generation_mtime_ns == Some(generation)
        && row.last_offset == closed;
    let pinned = row.native_input_within(end.file, row.tmux_session_name.as_deref()?, opener);
    let path = std::path::Path::new(row.output_path.as_deref()?);
    let metadata = std::fs::metadata(path).ok()?;
    (row.session_id.as_deref() == Some(end.session.as_str())
        && !end.session.is_empty()
        && path == end.source
        && metadata.len() == end.through
        && crate::services::tui_o::shadow::capture::file_identity(&metadata) == end.file
        && start <= opener.0
        && opener.1 <= closed
        && (typed || pinned)
        && row
            .tui_terminal_source_file_identity
            .is_none_or(|file| file == end.file)
        && row
            .tui_terminal_generation_mtime_ns
            .is_none_or(|stamp| stamp == generation)
        && row.last_offset <= end.through)
        .then_some((start, closed))
}
