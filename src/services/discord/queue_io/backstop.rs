use super::*;

/// One task owns this slot until all arm requests have been evaluated.
#[derive(Default)]
pub struct QueueKickSlot {
    pub wake: tokio::sync::Notify,
    pub pending_request: std::sync::atomic::AtomicBool,
    #[cfg(any(test, feature = "test-support"))]
    request_acks: std::sync::Mutex<cancel_backstop_test_support::DeferredRequestAcks>,
}

impl QueueKickSlot {
    pub(in crate::services) fn new() -> Self {
        Self {
            wake: tokio::sync::Notify::new(),
            pending_request: std::sync::atomic::AtomicBool::new(false),
            #[cfg(any(test, feature = "test-support"))]
            request_acks: Default::default(),
        }
    }

    fn request(&self, wake_existing: bool) {
        self.pending_request
            .store(true, std::sync::atomic::Ordering::Release);
        if wake_existing {
            self.wake.notify_one();
        }
    }

    fn consume_requests(&self) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        {
            let mut acks = self.request_acks.lock().unwrap();
            let requested = self.pending_request.swap(false, std::sync::atomic::Ordering::AcqRel);
            let pending = std::mem::take(&mut acks.pending);
            acks.evaluating.extend(pending);
            requested
        }
        #[cfg(not(any(test, feature = "test-support")))]
        self.pending_request.swap(false, std::sync::atomic::Ordering::AcqRel)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn request_observed(&self, channel: ChannelId, wake_existing: bool) {
        let mut acks = self.request_acks.lock().unwrap();
        acks.pending
            .extend(cancel_backstop_test_support::deferred_request_started(
                channel,
            ));
        self.request(wake_existing);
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
    slot: Arc<QueueKickSlot>,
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
                "Queued kickoff task dropped before normal slot release"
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

pub(in crate::services::discord) fn kick_queue_after_transition(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    held_channel: ChannelId,
    queue_channel: ChannelId,
    reason: &'static str,
) {
    let lock = shared.session_transition_locks.lock(held_channel);
    let (shared, provider) = (shared.clone(), provider.clone());
    lock.after_release(queue_channel, move || {
        schedule_deferred_idle_queue_kickoff_immediate(shared, provider, queue_channel, reason);
    });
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
            "Idle queue completion listener: Discord REST credentials unavailable; queues stay on disk"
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
                        &shared, &provider, event.channel_id, "turn_completion_event",
                    ).await;
                    #[cfg(any(test, feature = "test-support"))]
                    cancel_backstop_test_support::listener_event_completed(event.channel_id);
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(provider = provider.as_str(), skipped, "Turn completion receiver lagged; reconciling ready queues");
                    let _ = reconcile_all_ready_idle_queues(
                        &shared,
                        &provider,
                        "turn_completion_event_lagged",
                    )
                    .await;
                    #[cfg(any(test, feature = "test-support"))]
                    cancel_backstop_test_support::completion_listener_lagged();
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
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
            #[cfg(any(test, feature = "test-support"))]
            entry
                .get()
                .request_observed(channel_id, profile.wakes_existing_task());
            #[cfg(not(any(test, feature = "test-support")))]
            entry.get().request(profile.wakes_existing_task());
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
            let slot = Arc::new(QueueKickSlot::new());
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
        let direct = input_owner::closed::owned(&shared, channel_id).await;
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
        let mut start_legacy = !direct && !input_owner::closed::owned(&shared, channel_id).await;
        loop {
            let requested = slot.consume_requests();
            if start_legacy || requested {
                #[cfg(unix)]
                let handled = if input_owner::closed::owned(&shared, channel_id).await {
                    (shared.router_ports.owner_wake)(&shared, channel_id);
                    true
                } else {
                    false
                };
                #[cfg(not(unix))]
                let handled = false;
                if !handled {
                    kick_idle_queue_channel_if_context_available(&shared, &provider, channel_id, reason)
                        .await;
                }
                start_legacy = false;
            }
            #[cfg(any(test, feature = "test-support"))]
            slot.complete_requests();
            if backlog_guard.release() {
                break;
            }
        }
    });
}
