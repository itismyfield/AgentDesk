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
    Wait,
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

/// The switch is read first: closed, no REST call, classifier read or claim follows. The gate is
/// then asked with the channel's actual parent, over `http` or, for `None`, the runtime's handle.
pub async fn queued_reach(
    http: Option<&Arc<serenity::Http>>,
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) -> QueuedReach {
    if !(shared.router_ports.queued_head_ready)(provider, channel_id) {
        return QueuedReach::Closed;
    }
    if snapshot.intervention_queue.is_empty() || held(provider, channel_id, snapshot) {
        return QueuedReach::NoCandidate;
    }
    let mut parent_read_retries = [1, 3, 7]
        .into_iter()
        .take(if http.is_none() { 3 } else { 0 });
    let runtime_http;
    let http = match http {
        Some(http) => http,
        None => {
            runtime_http = shared.serenity_http_or_token_fallback();
            let Some(http) = runtime_http.as_ref() else {
                return QueuedReach::Wait;
            };
            http
        }
    };
    // An unread parent is no parent-less channel: a thread its parent gates would read closed.
    let parent = loop {
        match session_runtime::checked_thread_parent(http, channel_id).await {
            Ok(parent) => break parent,
            Err(serenity::Error::Http(error))
                if (error
                    .status_code()
                    .is_some_and(|status| status.is_server_error())
                    || matches!(&error, serenity::http::HttpError::Request(request)
                        if request.is_connect() || request.is_timeout())) =>
            {
                let Some(delay) = parent_read_retries.next() else {
                    tracing::warn!(
                        channel_id = channel_id.get(),
                        "queued parent observation retries exhausted"
                    );
                    return QueuedReach::Wait;
                };
                tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
            }
            Err(_) => return QueuedReach::Wait,
        }
    };
    let gate = shared.router_ports.queued_head_inject_covers;
    if !(shared.router_ports.queued_head_ready)(provider, channel_id) || !gate(channel_id, parent) {
        return QueuedReach::Closed;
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

pub(in crate::services::discord) async fn run_queued_lane(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
    reason: &'static str,
) {
    let reach = queued_reach(None, shared, provider, channel_id, snapshot).await;
    if reach == QueuedReach::Ready {
        kick_queued_only_channel_if_context_available(shared, provider, channel_id, reason).await;
    }
}
