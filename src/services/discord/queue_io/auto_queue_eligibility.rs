//! Whether an automatic entry point may offer the queue's first ready input to a busy TUI,
//! decided apart from whether it may start an idle turn: a live turn ends the start, not the paste.
use super::*;
use crate::services::discord::busy_followup_retry_store::input_class;
use crate::services::turn_orchestrator::prefix::{self, Prefix};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueuedReach {
    NoCandidate,
    Wait,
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

pub fn queued_reach(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) -> QueuedReach {
    if !(shared.router_ports.queued_head_ready)(provider, channel_id)
        || snapshot.intervention_queue.is_empty()
        || held(provider, channel_id, snapshot)
    {
        return QueuedReach::NoCandidate;
    }
    let class = |item: &Intervention| input_class(provider, channel_id, item);
    let queue = &snapshot.intervention_queue;
    match prefix::select(queue, class) {
        Prefix::Ready { at } if prefix::eligible(&queue[at]) => QueuedReach::Ready,
        Prefix::Unavailable => QueuedReach::Wait,
        // The actor refuses an untypable first ready input; the idle start takes it later.
        Prefix::Ready { .. } | Prefix::None => QueuedReach::NoCandidate,
    }
}

/// The queued-only lane of an entry point whose own idle rule said no: paste the first ready
/// input if one stands, then leave the slow backstop to watch whatever remains.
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
    if reach != QueuedReach::NoCandidate {
        arm_slow_idle_queue_backstop_if_queue_nonempty(shared, provider, channel_id, reason).await;
    }
}
