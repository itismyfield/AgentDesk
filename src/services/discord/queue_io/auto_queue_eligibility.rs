//! Whether an automatic entry point may offer the queue's first ready input to a busy TUI,
//! decided apart from whether it may start an idle turn: a live turn ends the start, not the paste.
use super::*;
use crate::services::discord::busy_followup_retry_store::input_class;
use crate::services::turn_orchestrator::prefix::{self, Prefix};

/// What one look at a channel found for the queued-only lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueuedReach {
    /// The switch or the channel gate is closed: nothing beyond the entry point's own rule runs.
    Closed,
    /// Nothing typable is ready to paste, or the channel is held by recovery or cleanup.
    NoCandidate,
    /// A typable first ready input stands behind nothing but parked ones.
    Ready,
}

/// The holds every automatic lane keeps: recovery, a terminal cleanup retry and a pending
/// synthetic start.
fn held(provider: &ProviderKind, channel_id: ChannelId, snapshot: &ChannelMailboxSnapshot) -> bool {
    snapshot.recovery_started_at.is_some()
        || tui_direct_pending_start::pending_synthetic_start_blocks_idle_kickoff(
            provider.as_str(),
            channel_id.get(),
        )
}

pub fn first_ready(
    provider: &ProviderKind,
    channel: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) -> Option<serenity::MessageId> {
    let queue = &snapshot.intervention_queue;
    match prefix::select(queue, |item| input_class(provider, channel, item)) {
        Prefix::Ready { at } if prefix::eligible(&queue[at]) =>
            Some(queue[at].message_id),
        _ => None,
    }
}

pub fn queued_reach(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) -> QueuedReach {
    if !(shared.router_ports.queued_head_ready)(provider, channel_id) {
        return QueuedReach::Closed;
    }
    if !held(provider, channel_id, snapshot) && first_ready(provider, channel_id, snapshot).is_some() {
        QueuedReach::Ready
    } else {
        QueuedReach::NoCandidate
    }
}

pub(in crate::services::discord) async fn run_queued_lane(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
    reason: &'static str,
) {
    let reach = queued_reach(shared, provider, channel_id, snapshot);
    if reach == QueuedReach::Ready {
        kick_queued_only_channel_if_context_available(shared, provider, channel_id, reason).await;
    }
}
