#[cfg(any(test, feature = "test-support"))]
#[path = "backstop_hook_test_support.rs"]
pub mod hook_tests;

use super::*;

#[derive(Default)]
pub struct BackstopSlot {
    pending_request: std::sync::atomic::AtomicBool,
    #[cfg(any(test, feature = "test-support"))]
    request_acks: std::sync::Mutex<cancel_backstop_test_support::DeferredRequestAcks>,
}

impl BackstopSlot {
    fn request(&self, _channel: ChannelId) {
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
struct DeferredHookBacklogGuard {
    shared: Arc<SharedData>,
    channel_id: ChannelId,
    slot: Arc<BackstopSlot>,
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
    fn claim(shared: &Arc<SharedData>, channel_id: ChannelId) -> Option<Self> {
        let slot = match shared.restart.deferred_hook_channels.entry(channel_id) {
            dashmap::mapref::entry::Entry::Occupied(entry) => {
                entry.get().request(channel_id);
                return None;
            }
            dashmap::mapref::entry::Entry::Vacant(entry) => {
                let slot = Arc::new(BackstopSlot::default());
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

pub use self::schedule_deferred_idle_queue_kickoff as schedule_deferred_idle_queue_kickoff_immediate;

pub struct QueueReleaseWatch {
    shared: std::sync::Weak<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
    pg: Option<(sqlx::PgPool, crate::services::chat::pg_wakeup::Subscription)>,
    config: tokio::sync::watch::Receiver<Option<Arc<crate::config::Config>>>,
}

impl QueueReleaseWatch {
    pub fn observe(shared: &Arc<SharedData>, provider: &ProviderKind, channel: ChannelId) -> Self {
        use crate::services::chat::pg_wakeup::subscribe_queue_release;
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

pub(in crate::services::chat) fn schedule_recovered_queue_kick(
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

pub(in crate::services::chat) async fn reconcile_all_ready_idle_queues(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    reason: &'static str,
) {
    tracing::debug!(
        provider = provider.as_str(),
        reason,
        "reconciling queued channel owners"
    );
    queue_dispatch::kickoff::kickoff_idle_queues(shared, provider, false).await;
}

pub fn spawn_turn_completion_idle_queue_listener(shared: Arc<SharedData>, provider: ProviderKind) {
    let mut rx = super::turn_completion_events::subscribe_turn_completion_events(shared.as_ref());
    let mut switches = shared
        .pg_pool
        .as_ref()
        .map(crate::services::chat::pg_wakeup::subscribe_channel_switches);
    super::task_supervisor::spawn_observed("turn_completion_idle_queue_listener", async move {
        use crate::services::chat::pg_wakeup::FALLBACK;
        use crate::services::tui_o::ownership::{GatewayOwnership, gate};
        let mut left = crate::services::agy_acp::relay::launch::BACKGROUND_CHANGED.subscribe();
        let mut configs = crate::config_live_reload::subscribe();
        let mut sweep = tokio::time::interval_at(tokio::time::Instant::now() + FALLBACK, FALLBACK);
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        reconcile_all_ready_idle_queues(&shared, &provider, "turn_completion_listener_start").await;
        #[cfg(any(test, feature = "test-support"))]
        for (channel_id, _) in shared.mailboxes.snapshot_all().await {
            cancel_backstop_test_support::set_listener_ready(channel_id);
        }
        loop {
            let event = tokio::select! {
                event = rx.recv() => event,
                Ok(()) = left.changed(), if switches.is_some() => {
                    shared.resume_switches(None).await;
                    queue_dispatch::kickoff::kickoff_idle_queues(&shared, &provider, true).await;
                    continue;
                }
                Ok(()) = configs.changed() => {
                    for (channel, _) in shared.mailboxes.snapshot_all().await {
                        let Some(mailbox) = shared.mailbox_peek(channel) else {
                            continue;
                        };
                        let resumed = mailbox.v2_request(|slot| {
                            slot.as_mut().map_or(Ok(false), |owner| owner.resume_setup_wait())
                        });
                        if resumed.await == Ok(true) {
                            queue_dispatch::kickoff::wake_owner(&shared, &provider, channel).await;
                        }
                    }
                    continue;
                }
                _ = sweep.tick(), if switches.is_some() => {
                    if let Some(pool) = &shared.pg_pool {
                        for (id, state) in shared.mailboxes.snapshot_all().await {
                            if state.owed_setup_cleanup && let Some(handle) = shared.mailbox_peek(id) {
                                crate::services::chat::queue::setup_notice::clear_setup_later(pool, &handle, provider.as_str(), id.get());
                            }
                        }
                    }
                    if matches!(gate(provider.as_str()).current(), GatewayOwnership::Owned { .. }) {
                        shared.resume_switches(None).await;
                    }
                    continue;
                }
                id = async { switches.as_mut().unwrap().changed().await }, if switches.is_some() => {
                    shared.resume_switches(id).await;
                    if let Some(id) = id {
                        shared.resume_settings(ChannelId::new(id), true).await;
                    } else {
                        queue_dispatch::kickoff::kickoff_idle_queues(&shared, &provider, true).await;
                    }
                    continue;
                }
            };
            match event {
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
                    let _ = shared.transfer_waiting(event.channel_id).await;
                    queue_dispatch::kickoff::wake_owner(&shared, &provider, event.channel_id).await;
                    #[cfg(any(test, feature = "test-support"))]
                    cancel_backstop_test_support::listener_event_completed(event.channel_id);
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(
                        skipped,
                        "Queue completion listener missed events; reconciling queued channels"
                    );
                    shared.resume_switches(None).await;
                    reconcile_all_ready_idle_queues(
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
    });
}

pub fn schedule_deferred_idle_queue_kickoff(
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel_id: ChannelId,
    reason: &'static str,
) {
    let Some(backlog_guard) = DeferredHookBacklogGuard::claim(&shared, channel_id) else {
        return;
    };
    let slot = backlog_guard.slot.clone();
    #[cfg(any(test, feature = "test-support"))]
    slot.observe_initial_request(channel_id);
    super::task_supervisor::spawn_observed("deferred_idle_queue_kickoff", async move {
        loop {
            slot.consume_requests();
            tracing::debug!(channel_id = channel_id.get(), reason, "queued owner wake");
            queue_dispatch::kickoff::wake_owner(&shared, &provider, channel_id).await;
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
