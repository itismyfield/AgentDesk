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
            kick_queued_only_channel_if_context_available(shared, provider, channel_id, reason).await;
        }
        QueuedReach::Wait => retry_dependency_read(shared, provider, channel_id, reason),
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
    shared.restart.queued_dependency_reads.insert(key)
        .then(|| ReadWatch(Arc::downgrade(shared), key))
}

pub(in crate::services::discord) fn retry_dependency_read(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    reason: &'static str,
) {
    let Some(w) = track(shared, channel, "busy_eligibility") else { return; };
    let provider = provider.clone();
    super::super::task_supervisor::spawn_observed("queued_input_dependency_read", async move {
        loop {
            tokio::time::sleep(DEPENDENCY_RETRY_DELAY).await;
            let Some(shared) = w.0.upgrade() else { return; };
            if input_owner::closed::owned(&shared, channel).await {
                return;
            }
            let snapshot = super::super::mailbox_snapshot(&shared, channel).await;
            match queued_reach(None, &shared, &provider, channel, &snapshot).await {
                QueuedReach::Wait => {}
                QueuedReach::Ready => {
                    drop(w);
                    input_owner::closed::closed(&shared, &provider, channel, reason);
                    return;
                }
                QueuedReach::Closed | QueuedReach::NoCandidate => return,
            }
        }
    });
}

pub(in crate::services::discord) fn retry_preserved_start(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    message: MessageId,
    reason: &'static str,
) {
    let Some(w) = track(shared, channel, reason) else { return; };
    let provider = provider.clone();
    super::super::task_supervisor::spawn_observed("queued_start_dependency_error", async move {
        tokio::time::sleep(DEPENDENCY_RETRY_DELAY).await;
        let Some(shared) = w.0.upgrade() else { return; };
        drop(w);
        let snapshot = super::super::mailbox_snapshot(&shared, channel).await;
        let head = snapshot.intervention_queue.first().map(|input| input.message_id);
        let legacy_reservation = snapshot.pending_user_dispatch == Some(message);
        let marker = crate::services::turn_orchestrator::load_channel_pending_dispatch_marker;
        if head == Some(message)
            || legacy_reservation
            || (head.is_none() && marker(&provider, &shared.token_hash, channel)
                .is_some_and(|(entry, _)| entry.message_id == message))
        {
            input_owner::closed::closed(&shared, &provider, channel, reason);
        }
    });
}

pub(in crate::services::discord) fn retry_orphan_expiry(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) {
    let (Some(message), Some(at)) = (snapshot.pending_user_dispatch, snapshot.pending_user_dispatch_since)
        else { return; };
    let after = crate::services::turn_orchestrator::PENDING_USER_DISPATCH_LEASE_ORPHAN_AFTER;
    let remaining = after.saturating_sub(at.elapsed());
    if remaining.is_zero() && !snapshot.pending_user_dispatch_lease_held_by_caller {
        return;
    }
    let Some(w) = track(shared, channel, "dispatch_orphan_expiry") else { return; };
    let provider = provider.clone();
    super::super::task_supervisor::spawn_observed("queued_dispatch_lease_expiry", async move {
        let mut delay = remaining;
        loop {
            tokio::time::sleep(delay).await;
            let Some(shared) = w.0.upgrade() else { return; };
            let latest = super::super::mailbox_snapshot(&shared, channel).await;
            if latest.pending_user_dispatch != Some(message) || latest.pending_user_dispatch_since != Some(at) {
                return;
            }
            if !latest.pending_user_dispatch_lease_held_by_caller {
                drop(w);
                if super::has_dispatch_marker(&shared, &provider, channel, message) {
                    input_owner::closed::closed(&shared, &provider, channel, "dispatch_orphan_expiry");
                }
                return;
            }
            delay = DEPENDENCY_RETRY_DELAY;
        }
    });
}


#[derive(Clone, Copy)]
pub(in crate::services::discord) enum IdleDependency {
    Routing,
    #[cfg(unix)]
    Workspace,
    HostReadiness,
    RetryRecord,
}

pub(in crate::services::discord) fn wait_for_idle_dependency(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    dependency: IdleDependency,
) {
    let reason = match dependency {
        IdleDependency::Routing => "queued_rest_route_read",
        #[cfg(unix)]
        IdleDependency::Workspace => "queued_workspace_ready",
        IdleDependency::HostReadiness => "queued_host_ready",
        IdleDependency::RetryRecord => "queued_retry_record_read",
    };
    let Some(w) = track(shared, channel, reason) else { return; };
    let provider = provider.clone();
    super::super::task_supervisor::spawn_observed("queued_dependency_available", async move {
        loop {
            tokio::time::sleep(DEPENDENCY_RETRY_DELAY).await;
            let Some(shared) = w.0.upgrade() else { return; };
            if input_owner::closed::owned(&shared, channel).await {
                return;
            }
            let snapshot = super::super::mailbox_snapshot(&shared, channel).await;
            if !super::idle_queue_snapshot_has_pending_or_marker_backlog(&shared, &provider, channel, &snapshot) {
                return;
            }
            let open = match dependency {
                IdleDependency::Routing => {
                    let Some(http) = shared.serenity_http_or_token_fallback() else { continue; };
                    let settings = shared.settings.read().await.clone();
                    let (routed, unavailable) = session_runtime::validate_queue_channel_route(
                        &http, &provider, &settings, channel, None,
                    ).await;
                    if routed.is_err() && !unavailable {
                        return;
                    }
                    routed.is_ok()
                }
                #[cfg(unix)]
                IdleDependency::Workspace => !queue_dispatch::canary_workspace::parked(&shared, &provider, channel).await,
                IdleDependency::HostReadiness => !(shared.router_ports.promote_readiness_blocked)(&shared, &provider, channel).await,
                IdleDependency::RetryRecord => super::super::automatic_queue_progression(&shared, &provider, channel, &snapshot)
                    != super::super::AutomaticQueueProgression::BlockedByUnreadableRetryState,
            };
            if open {
                drop(w);
                input_owner::closed::closed(&shared, &provider, channel, reason);
                return;
            }
        }
    });
}


pub(super) fn retry_refused_marker(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    message: MessageId,
) {
    let Some(w) = track(shared, channel, "queued_start_refusal_marker") else { return; };
    let provider = provider.clone();
    super::super::task_supervisor::spawn_observed("queued_start_refusal_marker", async move {
        loop {
            tokio::time::sleep(DEPENDENCY_RETRY_DELAY).await;
            let Some(shared) = w.0.upgrade() else { return; };
            if !super::has_dispatch_marker(&shared, &provider, channel, message) {
                return;
            }
            if !shared.mailbox(channel).retire_refused_dispatch_marker(
                message, super::super::queue_persistence_context(&shared, &provider, channel),
            ).await {
                return;
            }
            if !super::has_dispatch_marker(&shared, &provider, channel, message) {
                drop(w);
                input_owner::closed::closed(&shared, &provider, channel, "queued_start_refused");
                return;
            }
        }
    });
}
