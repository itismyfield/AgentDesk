#[cfg(any(test, feature = "test-support"))]
#[path = "backstop_hook_test_support.rs"]
pub mod hook_tests;

use super::*;

/// One task owns this slot until all arm requests have been evaluated.
#[derive(Default)]
pub struct BackstopSlot {
    pub wake: tokio::sync::Notify,
    pub pending_request: std::sync::atomic::AtomicBool,
    #[cfg(any(test, feature = "test-support"))]
    request_acks: std::sync::Mutex<cancel_backstop_test_support::DeferredRequestAcks>,
}

impl BackstopSlot {
    pub(in crate::services) fn new() -> Self {
        Self {
            wake: tokio::sync::Notify::new(),
            pending_request: std::sync::atomic::AtomicBool::new(false),
            #[cfg(any(test, feature = "test-support"))]
            request_acks: Default::default(),
        }
    }

    fn request(&self, wake_existing: bool, _observer: Option<ChannelId>) {
        #[cfg(any(test, feature = "test-support"))]
        let _registration = _observer.map(|channel| {
            let mut acks = self.request_acks.lock().unwrap();
            acks.pending
                .extend(cancel_backstop_test_support::deferred_request_started(
                    channel,
                ));
            acks
        });
        self.pending_request
            .store(true, std::sync::atomic::Ordering::Release);
        if wake_existing {
            self.wake.notify_one();
        }
    }

    /// Whether a schedule coalesced into this slot since the last call.
    fn consume_requests(&self) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        let mut acks = self.request_acks.lock().unwrap();
        let requested = self
            .pending_request
            .swap(false, std::sync::atomic::Ordering::AcqRel);
        #[cfg(any(test, feature = "test-support"))]
        {
            let pending = std::mem::take(&mut acks.pending);
            acks.evaluating.extend(pending);
        }
        requested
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
    active: bool,
}

pub const DEFERRED_IDLE_QUEUE_KICKOFF_INITIAL_DELAY: std::time::Duration =
    std::time::Duration::from_secs(2);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeferredIdleQueueKickoffProfile {
    Normal,
    ImmediateOnce,
}

impl DeferredIdleQueueKickoffProfile {
    fn initial_presleep(self) -> std::time::Duration {
        match self {
            Self::Normal => DEFERRED_IDLE_QUEUE_KICKOFF_INITIAL_DELAY,
            Self::ImmediateOnce => std::time::Duration::ZERO,
        }
    }

    fn wakes_existing_task(self) -> bool {
        matches!(self, Self::ImmediateOnce)
    }
}

/// #3005/#4048: pre-sleep before the one non-event deferred-drain attempt.
/// Completion events bypass this helper and kick their channel immediately.
/// Every other caller keeps the 2s delay to avoid restart-window spin.
#[cfg(any(test, feature = "test-support"))]
pub fn deferred_idle_queue_initial_presleep(immediate_once: bool) -> std::time::Duration {
    if immediate_once {
        DeferredIdleQueueKickoffProfile::ImmediateOnce.initial_presleep()
    } else {
        DeferredIdleQueueKickoffProfile::Normal.initial_presleep()
    }
}

impl Drop for DeferredHookBacklogGuard {
    fn drop(&mut self) {
        if self.active {
            self.shared
                .restart
                .deferred_hook_channels
                .remove_if(&self.channel_id, |_, slot| Arc::ptr_eq(slot, &self.slot));
            tracing::warn!(
                channel_id = self.channel_id.get(),
                "Deferred kickoff stopped before slot release"
            );
            self.finish_task();
        }
    }
}

impl DeferredHookBacklogGuard {
    fn finish_task(&mut self) {
        if self.active {
            self.shared
                .restart
                .deferred_hook_backlog
                .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            self.active = false;
        }
    }

    fn release(&mut self) -> bool {
        if !self.active {
            return true;
        }
        let removed =
            self.shared
                .restart
                .deferred_hook_channels
                .remove_if(&self.channel_id, |_, slot| {
                    Arc::ptr_eq(slot, &self.slot)
                        && !slot
                            .pending_request
                            .load(std::sync::atomic::Ordering::Acquire)
                });
        let own_slot_remains = removed.is_none()
            && self
                .shared
                .restart
                .deferred_hook_channels
                .get(&self.channel_id)
                .is_some_and(|slot| Arc::ptr_eq(slot.value(), &self.slot));
        if own_slot_remains {
            return false;
        }
        self.finish_task();
        true
    }
}

pub fn schedule_deferred_idle_queue_kickoff(
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel_id: ChannelId,
    reason: &'static str,
) {
    schedule_deferred_idle_queue_kickoff_inner(
        shared,
        provider,
        channel_id,
        reason,
        DeferredIdleQueueKickoffProfile::Normal,
    );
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
    schedule_deferred_idle_queue_kickoff_inner(
        shared,
        provider,
        channel_id,
        reason,
        DeferredIdleQueueKickoffProfile::ImmediateOnce,
    );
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

pub fn kick_after_transition(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    held: ChannelId,
    reason: &'static str,
) {
    let key = (channel, held);
    if !shared
        .restart
        .queue_transition_waiters
        .lock()
        .unwrap()
        .insert(key)
    {
        return;
    }
    let shared = shared.clone();
    let provider = provider.clone();
    let lock = shared.session_transition_locks.lock(held);
    super::task_supervisor::spawn_observed("queue_transition_released", async move {
        let guard = lock.lock_owned().await;
        shared
            .restart
            .queue_transition_waiters
            .lock()
            .unwrap()
            .remove(&key);
        drop(guard);
        schedule_deferred_idle_queue_kickoff_immediate(shared, provider, channel, reason);
    });
}

/// An input owner's queue is woken by its own events, never by a backstop timer.
async fn owned(shared: &SharedData, channel_id: ChannelId) -> bool {
    #[cfg(unix)]
    return super::input_owner::ingress::installed(&shared.mailbox(channel_id)).await == Ok(true);
    #[cfg(not(unix))]
    {
        let _ = (shared, channel_id);
        false
    }
}

/// Hands schedules taken from a slot (`coalesced`) to the channel's owner as its wake.
fn wake_coalesced(shared: &Arc<SharedData>, channel_id: ChannelId, coalesced: bool) {
    if coalesced {
        #[cfg(unix)]
        (shared.router_ports.owner_wake)(shared, channel_id);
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
            "Idle queue completion listener: Discord REST credentials unavailable; could not reconcile queued channels"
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
        let _ =
            reconcile_all_ready_idle_queues(&shared, &provider, "turn_completion_listener_start")
                .await;
        #[cfg(any(test, feature = "test-support"))]
        for (channel_id, _) in shared.mailboxes.snapshot_all().await {
            cancel_backstop_test_support::set_listener_ready(channel_id);
        }
        loop {
            match rx.recv().await {
                Ok(event) => {
                    #[cfg(unix)]
                    super::zombie_foreground_release::release_cancelled_after_turn_signal(
                        &shared,
                        &provider,
                        event.channel_id,
                    )
                    .await;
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
                    let _ = kick_idle_queue_channel_if_context_available(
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
                        "turn completion lagged; reconciling queued channels"
                    );
                    let _ = reconcile_all_ready_idle_queues(
                        &shared,
                        &provider,
                        "turn_completion_event_lagged",
                    )
                    .await;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    tracing::error!("turn completion bus closed");
                    break;
                }
            }
        }
    });
}

fn schedule_deferred_idle_queue_kickoff_inner(
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel_id: ChannelId,
    reason: &'static str,
    profile: DeferredIdleQueueKickoffProfile,
) {
    let slot = match shared.restart.deferred_hook_channels.entry(channel_id) {
        dashmap::mapref::entry::Entry::Occupied(entry) => {
            entry
                .get()
                .request(profile.wakes_existing_task(), Some(channel_id));
            tracing::debug!(
                provider = provider.as_str(),
                channel_id = channel_id.get(),
                reason,
                immediate = matches!(profile, DeferredIdleQueueKickoffProfile::ImmediateOnce),
                wake_existing = profile.wakes_existing_task(),
                "Deferred drain: kickoff already active for channel; coalescing duplicate request"
            );
            return;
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
    let mut backlog_guard = DeferredHookBacklogGuard {
        shared: shared.clone(),
        channel_id,
        slot: slot.clone(),
        active: true,
    };
    #[cfg(any(test, feature = "test-support"))]
    slot.observe_initial_request(channel_id);
    super::task_supervisor::spawn_observed("deferred_idle_queue_kickoff", async move {
        // An owner takes the scheduling event as one direct wake, with no presleep or backstop.
        let direct = owned(&shared, channel_id).await;
        #[cfg(unix)]
        if direct {
            (shared.router_ports.owner_wake)(&shared, channel_id);
        }
        let initial_presleep = profile.initial_presleep();
        if !direct && !initial_presleep.is_zero() {
            tokio::select! {
                _ = tokio::time::sleep(initial_presleep) => {}
                _ = slot.wake.notified() => {}
            }
        }
        loop {
            let requested = slot.consume_requests();
            let owner = owned(&shared, channel_id).await;
            #[cfg(any(test, feature = "test-support"))]
            hook_tests::owner_answered_for_tests(channel_id, owner).await;
            if owner {
                wake_coalesced(&shared, channel_id, requested);
            } else {
                let _ = kick_idle_queue_channel_if_context_available(
                    &shared, &provider, channel_id, reason,
                )
                .await;
            }
            #[cfg(any(test, feature = "test-support"))]
            slot.complete_requests();
            if backlog_guard.release() {
                return;
            }
        }
    });
}
