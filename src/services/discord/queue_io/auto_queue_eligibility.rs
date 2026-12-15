//! Whether an automatic entry point may offer the queue's first ready input to a busy TUI,
//! decided apart from whether it may start an idle turn: a live turn ends the start, not the paste.
use super::*;
use crate::services::discord::busy_followup_retry_store::input_class;
use crate::services::turn_orchestrator::PENDING_USER_DISPATCH_LEASE_ORPHAN_AFTER;
use crate::services::turn_orchestrator::prefix::{self, Prefix};

/// What one look at a channel found for the queued-only lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueuedReach {
    /// The switch or the channel gate is closed: nothing beyond the entry point's own rule runs.
    Closed,
    /// Nothing typable is ready to paste, or the channel is held by recovery or cleanup.
    NoCandidate,
    /// The gate, the thread's parent, a retry record or the REST handle could not be read; look
    /// again in a minute.
    Wait,
    /// A typable first ready input stands behind nothing but parked ones.
    Ready,
}

/// The holds every automatic lane keeps: recovery, a terminal cleanup retry and a pending
/// synthetic start.
fn held(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) -> bool {
    snapshot.recovery_started_at.is_some()
        || cleanup_retry_inflight_blocks_idle_kickoff(shared, provider, channel_id)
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
    if snapshot.intervention_queue.is_empty() || held(shared, provider, channel_id, snapshot) {
        return QueuedReach::NoCandidate;
    }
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
    let Ok(parent) = session_runtime::checked_thread_parent(http, channel_id).await else {
        return QueuedReach::Wait;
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
    match queued_reach(None, shared, provider, channel_id, snapshot).await {
        QueuedReach::Ready => {
            kick_queued_only_channel_if_context_available(shared, provider, channel_id, reason)
                .await;
        }
        QueuedReach::Wait => {
            wait_for_dependency(shared, provider, channel_id, reason, Dependency::BusyOffer)
        }
        QueuedReach::Closed | QueuedReach::NoCandidate => {}
    }
}

const DEPENDENCY_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(60);

struct ReadWatch(std::sync::Weak<SharedData>, (ChannelId, &'static str));

impl Drop for ReadWatch {
    fn drop(&mut self) {
        if let Some(shared) = self.0.upgrade() {
            shared.restart.queued_dependency_reads.remove(&self.1);
        }
    }
}

fn track(shared: &Arc<SharedData>, channel: ChannelId, key: &'static str) -> Option<ReadWatch> {
    let key = (channel, key);
    shared
        .restart
        .queued_dependency_reads
        .insert(key)
        .then(|| ReadWatch(Arc::downgrade(shared), key))
}

type HostBlocked =
    for<'a> fn(
        &'a Arc<SharedData>,
        &'a ProviderKind,
        ChannelId,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>>;

#[derive(Clone, Copy)]
pub enum Dependency {
    BusyOffer,
    Routing,
    #[cfg(unix)]
    Workspace,
    HostReadiness(HostBlocked),
    RetryRecord,
    Start(MessageId),
    Orphan(MessageId, std::time::Instant),
    RefusedMarker(MessageId),
}

pub fn wait_for_dependency(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    reason: &'static str,
    dependency: Dependency,
) {
    let Some(w) = track(shared, channel, reason) else {
        return;
    };
    let provider = provider.clone();
    super::super::task_supervisor::spawn_observed("queued_dependency_available", async move {
        let mut delay = match dependency {
            Dependency::Orphan(_, at) => {
                PENDING_USER_DISPATCH_LEASE_ORPHAN_AFTER.saturating_sub(at.elapsed())
            }
            _ => DEPENDENCY_RETRY_DELAY,
        };
        loop {
            tokio::time::sleep(delay).await;
            let Some(shared) = w.0.upgrade() else {
                return;
            };
            if input_owner::closed::owned(&shared, channel).await {
                return;
            }
            match observe_dependency(&shared, &provider, channel, dependency).await {
                QueuedReach::Ready => {
                    drop(w);
                    input_owner::closed::closed(&shared, &provider, channel, reason);
                    return;
                }
                QueuedReach::Wait => delay = DEPENDENCY_RETRY_DELAY,
                _ => return,
            }
        }
    });
}

pub(in crate::services::discord) fn retry_orphan_expiry(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) {
    if let (Some(id), Some(at)) = (
        snapshot.pending_user_dispatch,
        snapshot.pending_user_dispatch_since,
    ) && (snapshot.pending_user_dispatch_lease_held_by_caller
        || at.elapsed() < PENDING_USER_DISPATCH_LEASE_ORPHAN_AFTER)
    {
        wait_for_dependency(
            shared,
            provider,
            channel,
            "dispatch_orphan_expiry",
            Dependency::Orphan(id, at),
        );
    }
}

pub(super) fn has_dispatch_marker(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    message: MessageId,
) -> bool {
    crate::services::turn_orchestrator::load_channel_pending_dispatch_marker_checked(
        provider,
        &shared.token_hash,
        channel,
    )
    .map_or(true, |value| {
        value.is_some_and(|(marker, _)| marker.message_id == message)
    })
}

async fn observe_dependency(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    dependency: Dependency,
) -> QueuedReach {
    use QueuedReach::{NoCandidate, Ready, Wait};
    let present = |id| has_dispatch_marker(shared, provider, channel, id);
    if let Dependency::RefusedMarker(id) = dependency {
        if !present(id)
            || !shared
                .mailbox(channel)
                .abandon_pending_dispatch(
                    id,
                    queue_persistence_context(shared, provider, channel),
                    true,
                )
                .await
        {
            return NoCandidate;
        }
        return if present(id) { Wait } else { Ready };
    }
    let snapshot = mailbox_snapshot(shared, channel).await;
    if let Dependency::Orphan(id, at) = dependency {
        if snapshot.pending_user_dispatch != Some(id)
            || snapshot.pending_user_dispatch_since != Some(at)
        {
            return NoCandidate;
        }
        return if snapshot.pending_user_dispatch_lease_held_by_caller {
            Wait
        } else if present(id) {
            Ready
        } else {
            NoCandidate
        };
    }
    if !idle_queue_snapshot_has_pending_or_marker_backlog(shared, provider, channel, &snapshot) {
        return NoCandidate;
    }
    let available = match dependency {
        Dependency::BusyOffer => {
            return queued_reach(None, shared, provider, channel, &snapshot).await;
        }
        Dependency::Routing => {
            let Some(http) = shared.serenity_http_or_token_fallback() else {
                return Wait;
            };
            let settings = shared.settings.read().await.clone();
            let (route, unread) = session_runtime::validate_queue_channel_route(
                &http, provider, &settings, channel, None,
            )
            .await;
            return match (route.is_ok(), unread) {
                (true, _) => Ready,
                (_, true) => Wait,
                _ => NoCandidate,
            };
        }
        #[cfg(unix)]
        Dependency::Workspace => {
            !queue_dispatch::canary_workspace::parked(shared, provider, channel).await
        }
        Dependency::HostReadiness(blocked) => !blocked(shared, provider, channel).await,
        Dependency::RetryRecord => {
            automatic_queue_progression(shared, provider, channel, &snapshot)
                != AutomaticQueueProgression::BlockedByUnreadableRetryState
        }
        Dependency::Start(id) => {
            return if snapshot.pending_user_dispatch == Some(id)
                || snapshot
                    .intervention_queue
                    .first()
                    .is_some_and(|entry| entry.message_id == id)
                || (snapshot.intervention_queue.is_empty() && present(id))
            {
                Ready
            } else {
                NoCandidate
            };
        }
        Dependency::RefusedMarker(_) | Dependency::Orphan(_, _) => return NoCandidate,
    };
    if available { Ready } else { Wait }
}
