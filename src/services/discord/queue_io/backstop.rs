#[cfg(any(test, feature = "test-support"))]
#[path = "backstop_hook_test_support.rs"]
pub mod hook_tests;

use super::*;

/// One task owns this slot until all arm requests have been evaluated.
#[derive(Default)]
pub struct BackstopSlot {
    pub wake: tokio::sync::Notify,
    pending_request: std::sync::atomic::AtomicBool,
    #[cfg(any(test, feature = "test-support"))]
    request_acks: std::sync::Mutex<cancel_backstop_test_support::DeferredRequestAcks>,
}

impl BackstopSlot {
    pub(in crate::services) fn new() -> Self {
        Self::default()
    }

    fn request(&self, immediate: bool, _channel: ChannelId) {
        #[cfg(any(test, feature = "test-support"))]
        let _registration = {
            let mut acks = self.request_acks.lock().unwrap();
            acks.pending
                .extend(cancel_backstop_test_support::deferred_request_started(
                    _channel,
                ));
            acks
        };
        self.pending_request
            .store(true, std::sync::atomic::Ordering::Release);
        if immediate {
            self.wake.notify_one();
        }
    }

    fn consume_requests(&self) {
        #[cfg(any(test, feature = "test-support"))]
        let mut acks = self.request_acks.lock().unwrap();
        self.pending_request
            .swap(false, std::sync::atomic::Ordering::AcqRel);
        #[cfg(any(test, feature = "test-support"))]
        {
            let pending = std::mem::take(&mut acks.pending);
            acks.evaluating.extend(pending);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    fn observe_initial_request(&self, channel: ChannelId) {
        self.request_acks.lock().unwrap().evaluating.extend(
            cancel_backstop_test_support::deferred_request_started(channel),
        );
    }

    #[cfg(any(test, feature = "test-support"))]
    fn complete_requests(&self) {
        let evaluating = std::mem::take(&mut self.request_acks.lock().unwrap().evaluating);
        for ack in evaluating {
            ack.complete();
        }
    }
}
/// Count each live task once, including panic cleanup, while preserving arm requests.
struct DeferredHookBacklogGuard {
    shared: Arc<SharedData>,
    channel_id: ChannelId,
    slot: Arc<BackstopSlot>,
}

const DEFERRED_IDLE_QUEUE_BACKSTOP_DELAY: std::time::Duration = std::time::Duration::from_secs(60);
pub const DEFERRED_IDLE_QUEUE_KICKOFF_INITIAL_DELAY: std::time::Duration =
    std::time::Duration::from_secs(2);
pub fn deferred_idle_queue_initial_presleep(immediate: bool) -> std::time::Duration {
    if immediate {
        std::time::Duration::ZERO
    } else {
        DEFERRED_IDLE_QUEUE_KICKOFF_INITIAL_DELAY
    }
}

impl Drop for DeferredHookBacklogGuard {
    fn drop(&mut self) {
        if self
            .shared
            .restart
            .deferred_hook_channels
            .remove_if(&self.channel_id, |_, slot| Arc::ptr_eq(slot, &self.slot))
            .is_some()
        {
            tracing::warn!(
                channel_id = self.channel_id.get(),
                "Deferred queue kickoff dropped before normal slot release"
            );
        }
        self.shared
            .restart
            .deferred_hook_backlog
            .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

impl DeferredHookBacklogGuard {
    fn claim(shared: &Arc<SharedData>, channel_id: ChannelId, immediate: bool) -> Option<Self> {
        let slot = match shared.restart.deferred_hook_channels.entry(channel_id) {
            dashmap::mapref::entry::Entry::Occupied(entry) => {
                entry.get().request(immediate, channel_id);
                return None;
            }
            dashmap::mapref::entry::Entry::Vacant(entry) => {
                let slot = Arc::new(BackstopSlot::new());
                entry.insert(slot.clone());
                slot
            }
        };
        shared
            .restart
            .deferred_hook_backlog
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Some(Self {
            shared: shared.clone(),
            channel_id,
            slot,
        })
    }

    fn release(&self) -> bool {
        use std::sync::atomic::Ordering;
        if let dashmap::mapref::entry::Entry::Occupied(entry) = self
            .shared
            .restart
            .deferred_hook_channels
            .entry(self.channel_id)
            && Arc::ptr_eq(entry.get(), &self.slot)
        {
            if self.slot.pending_request.load(Ordering::Acquire) {
                return false;
            }
            entry.remove();
        }
        true
    }
}

pub fn schedule_deferred_idle_queue_kickoff(
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel_id: ChannelId,
    reason: &'static str,
) {
    schedule_deferred_idle_queue_kickoff_inner(shared, provider, channel_id, reason, false);
}

/// #3005/#4048: variant for already-confirmed non-finalizer paths. Turn
/// completion now bypasses this helper through the completion-event listener;
/// this remains for internal paths that have an independent idle signal.
pub fn schedule_deferred_idle_queue_kickoff_immediate(
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel_id: ChannelId,
    reason: &'static str,
) {
    schedule_deferred_idle_queue_kickoff_inner(shared, provider, channel_id, reason, true);
}

pub struct QueueReleaseWatch {
    shared: std::sync::Weak<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
    pg: Option<(
        sqlx::PgPool,
        crate::services::discord::pg_wakeup::Subscription,
    )>,
    config: tokio::sync::watch::Receiver<Option<Arc<crate::config::Config>>>,
}

impl QueueReleaseWatch {
    pub fn observe(shared: &Arc<SharedData>, provider: &ProviderKind, channel: ChannelId) -> Self {
        use crate::services::discord::pg_wakeup::subscribe_queue_release;
        Self {
            shared: Arc::downgrade(shared),
            provider: provider.clone(),
            channel,
            pg: shared.pg_pool.as_ref().map(|pool| {
                (
                    pool.clone(),
                    subscribe_queue_release(pool, provider.as_str(), &channel.to_string()),
                )
            }),
            config: crate::config_live_reload::subscribe(),
        }
    }

    pub fn arm(self, reason: &'static str) {
        self.arm_until(std::future::pending(), reason);
    }

    pub fn arm_until(
        self,
        released: impl Future<Output = ()> + Send + 'static,
        reason: &'static str,
    ) {
        let Self {
            shared,
            provider,
            channel,
            mut pg,
            mut config,
        } = self;
        let Some(owner) = shared.upgrade() else {
            return;
        };
        let slot = owner.restart.queue_release_waits.entry(channel);
        let wait = super::task_supervisor::spawn_observed("queued_gate_release", async move {
            let has_pg = pg.is_some();
            let pg_changed = async {
                let (pool, release) = pg.as_mut().unwrap();
                tokio::select! { () = release.changed() => true, _ = pool.close_event() => false }
            };
            let changed = tokio::select! {
                changed = config.changed() => changed.is_ok(),
                open = pg_changed, if has_pg => open,
                () = released => true,
            };
            let Some(shared) = shared.upgrade() else {
                return;
            };
            let waits = &shared.restart.queue_release_waits;
            waits.remove_if(&channel, |_, wait| wait.id() == tokio::task::id());
            if changed {
                schedule_deferred_idle_queue_kickoff_immediate(shared, provider, channel, reason);
            }
        });
        if let dashmap::Entry::Occupied(previous) = &slot {
            previous.get().abort();
        }
        slot.insert(wait.abort_handle());
    }
}

pub(in crate::services::discord) fn schedule_recovered_queue_kick(
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
) {
    schedule_deferred_idle_queue_kickoff_immediate(
        shared,
        provider,
        channel,
        "channel_restart_recovered",
    );
}

async fn owned(shared: &SharedData, channel_id: ChannelId) -> bool {
    #[cfg(unix)]
    return super::input_owner::ingress::installed(&shared.mailbox(channel_id)).await == Ok(true);
    #[cfg(not(unix))]
    {
        let _ = (shared, channel_id);
        false
    }
}

pub(in crate::services::discord) async fn reconcile_all_ready_idle_queues(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    reason: &'static str,
) -> usize {
    let Some(transport) = QueueTransport::from_runtime(shared) else {
        tracing::debug!(
            provider = provider.as_str(),
            reason,
            "Idle queue completion listener: Discord REST credentials unavailable; queued inputs retained"
        );
        return 0;
    };

    tracing::debug!(
        provider = provider.as_str(),
        reason,
        "Idle queue completion listener: reconciling all queued channels from mailbox snapshots"
    );
    super::kickoff_idle_queues_with_deps(&transport.intake_deps(shared), provider).await
}

pub fn spawn_turn_completion_idle_queue_listener(shared: Arc<SharedData>, provider: ProviderKind) {
    // #4048 S3 lost-wakeup ordering: subscribe/register the broadcast receiver
    // synchronously first, then the task's first action is a mailbox snapshot
    // reconcile through `kickoff_idle_queues`. A completion racing this
    // registration is either delivered to `rx` or observed by that snapshot.
    let mut rx = super::turn_completion_events::subscribe_turn_completion_events(shared.as_ref());
    super::task_supervisor::spawn_observed("turn_completion_idle_queue_listener", async move {
        let sweep = async {
            let period = DEFERRED_IDLE_QUEUE_BACKSTOP_DELAY;
            let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticks.tick().await;
                for channel in queue_dispatch::kickoff::idle_channels(&shared, &provider).await {
                    schedule_deferred_idle_queue_kickoff_immediate(
                        shared.clone(),
                        provider.clone(),
                        channel,
                        "idle_queue_backstop",
                    );
                }
            }
        };
        let completions = async {
            let _ = reconcile_all_ready_idle_queues(
                &shared,
                &provider,
                "turn_completion_listener_start",
            )
            .await;
            #[cfg(any(test, feature = "test-support"))]
            for (channel_id, _) in shared.mailboxes.snapshot_all().await {
                cancel_backstop_test_support::set_listener_ready(channel_id);
            }
            loop {
                match rx.recv().await {
                    Ok(event) => {
                        if !event.queue_is_eligible() {
                            tracing::debug!(
                                target: "agentdesk::discord::turn_completion_events",
                                provider = provider.as_str(),
                                channel_id = event.channel_id.get(),
                                "mailbox release observed before terminal projection settled; queue kick withheld"
                            );
                            continue;
                        }
                        tracing::debug!(
                            target: "agentdesk::discord::turn_completion_events",
                            provider = provider.as_str(),
                            channel_id = event.channel_id.get(),
                            "queue-eligible completion event received; kicking idle queue channel"
                        );
                        kick_idle_queue_channel_if_context_available(
                            &shared,
                            &provider,
                            event.channel_id,
                            "turn_completion_event",
                        )
                        .await;
                        #[cfg(any(test, feature = "test-support"))]
                        cancel_backstop_test_support::listener_event_completed(event.channel_id);
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(
                            skipped,
                            "Queue completion listener missed events; reconciling queued channels"
                        );
                        let _ = reconcile_all_ready_idle_queues(
                            &shared,
                            &provider,
                            "turn_completion_event_lagged",
                        )
                        .await;
                        #[cfg(any(test, feature = "test-support"))]
                        for (channel, _) in shared.mailboxes.snapshot_all().await {
                            cancel_backstop_test_support::set_listener_ready(channel);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        tracing::error!("turn completion bus closed");
                        break;
                    }
                }
            }
        };
        tokio::select! {
            _ = sweep => {},
            () = completions => {},
        }
    });
}

fn schedule_deferred_idle_queue_kickoff_inner(
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel_id: ChannelId,
    reason: &'static str,
    immediate: bool,
) {
    let Some(backlog_guard) = DeferredHookBacklogGuard::claim(&shared, channel_id, immediate)
    else {
        return;
    };
    let slot = backlog_guard.slot.clone();
    #[cfg(any(test, feature = "test-support"))]
    slot.observe_initial_request(channel_id);
    super::task_supervisor::spawn_observed("deferred_idle_queue_kickoff", async move {
        let delay = deferred_idle_queue_initial_presleep(immediate);
        if !delay.is_zero() && !owned(&shared, channel_id).await {
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = slot.wake.notified() => {}
            }
        }
        loop {
            slot.consume_requests();
            let owner = owned(&shared, channel_id).await;
            #[cfg(any(test, feature = "test-support"))]
            hook_tests::owner_answered_for_tests(channel_id, owner).await;
            if owner {
                #[cfg(unix)]
                (shared.router_ports.owner_wake)(&shared, channel_id);
            } else {
                kick_idle_queue_channel_if_context_available(
                    &shared, &provider, channel_id, reason,
                )
                .await;
            }
            #[cfg(any(test, feature = "test-support"))]
            slot.complete_requests();
            #[cfg(any(test, feature = "test-support"))]
            cancel_backstop_test_support::pause_before_shutdown(channel_id).await;
            if backlog_guard.release() {
                return;
            }
        }
    });
}
