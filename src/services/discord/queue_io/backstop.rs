#[cfg(any(test, feature = "test-support"))]
#[path = "backstop_hook_test_support.rs"]
pub mod hook_tests;

use super::auto_queue_eligibility::{QueuedReach, queued_reach};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IdleQueueBackstopRearm {
    backlog_units: usize,
}

pub const DEFERRED_IDLE_QUEUE_KICKOFF_INITIAL_DELAY: std::time::Duration =
    std::time::Duration::from_secs(2);
pub const DEFERRED_IDLE_QUEUE_BACKSTOP_DELAY: std::time::Duration =
    std::time::Duration::from_secs(60);
const IDLE_QUEUE_BACKSTOP_WARN_TARGET: &str = "agentdesk::discord::idle_queue_backstop";

#[cfg(any(test, feature = "test-support"))]
static IDLE_QUEUE_BACKSTOP_FIRES_FOR_TESTS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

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

pub fn idle_queue_backstop_backlog_units(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) -> usize {
    if !idle_queue_snapshot_has_raw_rearm_backlog(shared, provider, channel_id, snapshot) {
        return 0;
    }
    if matches!(
        super::automatic_queue_progression(shared, provider, channel_id, snapshot),
        AutomaticQueueProgression::BlockedByCappedRetries
    ) {
        return 0;
    }
    snapshot.intervention_queue.len().max(1)
}

fn idle_queue_snapshot_has_raw_rearm_backlog(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) -> bool {
    !snapshot.intervention_queue.is_empty()
        || snapshot.pending_user_dispatch.is_some()
        || load_channel_pending_dispatch_marker(provider, &shared.token_hash, channel_id).is_some()
}

impl Drop for DeferredHookBacklogGuard {
    fn drop(&mut self) {
        if self.active {
            #[cfg(any(test, feature = "test-support"))]
            cancel_backstop_test_support::set_backstop_waiting(self.channel_id, false);
            self.shared
                .restart
                .deferred_hook_channels
                .remove_if(&self.channel_id, |_, slot| Arc::ptr_eq(slot, &self.slot));
            tracing::warn!(
                channel_id = self.channel_id.get(),
                "Idle queue backstop task dropped before normal slot release"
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
    use crate::services::tui_o::cutover::intake_route::{
        accepts_queued_input, local_writer_starting,
    };
    let reason = "channel_restart_recovered";
    if !local_writer_starting(provider.as_str(), channel.get()) {
        schedule_deferred_idle_queue_kickoff_immediate(shared, provider, channel, reason);
        return;
    }
    super::task_supervisor::spawn_observed("recovered_writer_queue_backstop", async move {
        #[cfg(unix)]
        if owned(&shared, channel).await {
            (shared.router_ports.owner_wake)(&shared, channel);
            return;
        }
        if accepts_queued_input(provider.as_str(), channel.get()).await {
            schedule_deferred_idle_queue_kickoff_immediate(shared, provider, channel, reason);
        } else {
            arm_slow_idle_queue_backstop_if_queue_nonempty(&shared, &provider, channel, reason)
                .await;
        }
    });
}

fn idle_queue_snapshot_blocked_by_live_turn(snapshot: &ChannelMailboxSnapshot) -> bool {
    !snapshot.active_turn_kind.is_background()
        && snapshot
            .cancel_token
            .as_ref()
            .is_some_and(|token| !token.cancelled.load(std::sync::atomic::Ordering::Relaxed))
}

fn idle_queue_snapshot_blocked_by_cancelled_anchor(snapshot: &ChannelMailboxSnapshot) -> bool {
    !snapshot.active_turn_kind.is_background()
        && snapshot
            .cancel_token
            .as_ref()
            .is_some_and(|token| token.cancelled.load(std::sync::atomic::Ordering::Relaxed))
}

async fn release_cancelled_backstop_anchor(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) -> bool {
    if matching_residue_owns_anchor(shared, channel_id, snapshot) {
        return false;
    }
    let snapshot = super::mailbox_snapshot(shared.as_ref(), channel_id).await;
    if !idle_queue_snapshot_blocked_by_cancelled_anchor(&snapshot)
        || matching_residue_owns_anchor(shared, channel_id, &snapshot)
    {
        return false;
    }
    super::zombie_foreground_release::release_zombie_foreground_turn_guarded(
        shared,
        provider,
        channel_id,
        "idle_queue_backstop",
        |observed| !matching_residue_owns_anchor(shared, channel_id, observed),
    )
    .await
    .released
}

fn matching_residue_owns_anchor(
    shared: &SharedData,
    channel_id: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) -> bool {
    shared
        .turn_finalizer
        .guarded_finish_residues()
        .get(&channel_id)
        .is_some_and(|residue| residue.matches_observed_owner(snapshot))
}

/// Backlog the queued-only lane still watches: nonzero while a first ready input stands, or its
/// state could not be read, on a channel whose gate is open.
async fn queued_lane_backlog_units(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) -> usize {
    let reach = queued_reach(None, shared, provider, channel_id, snapshot).await;
    if reach.rearms() {
        snapshot.intervention_queue.len().max(1)
    } else {
        0
    }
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

pub async fn arm_event_backstop_after_no_start_if_queue_nonempty(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    outcome: IdleQueueKickoffChannelOutcome,
    reason: &'static str,
) -> bool {
    if outcome.started || owned(shared, channel_id).await {
        return false;
    }
    let snapshot = super::mailbox_snapshot(shared.as_ref(), channel_id).await;
    let mut backlog_units =
        idle_queue_backstop_backlog_units(shared.as_ref(), provider, channel_id, &snapshot);
    if backlog_units == 0 {
        // Box the queued eligibility check so intake and restore futures stay small.
        backlog_units = Box::pin(queued_lane_backlog_units(
            shared, provider, channel_id, &snapshot,
        ))
        .await;
    }
    if backlog_units == 0 {
        return false;
    }
    schedule_single_slow_idle_queue_backstop(
        shared.clone(),
        provider.clone(),
        channel_id,
        reason,
        backlog_units,
    )
}

/// #4270 — busy-defer edge-trigger net: arm ONLY the slow (60s) fail-open
/// backstop for a channel, WITHOUT the fast 2s deferred kick. Used by (1) the
/// hosted-TUI busy-defer release path
/// (`release_mailbox_after_hosted_tui_busy_pre_submit`) and (2) the live
/// dispatch promote gate (`DiscordGateway::dispatch_queued_turn`), so a
/// still-busy follow-up does not fast-spin the kickoff: the watcher-idle
/// re-drain delivers the fast edge when the TUI reaches Idle, and this backstop
/// is the lost-wakeup net. Thin wrapper over
/// [`arm_event_backstop_after_no_start_if_queue_nonempty`] with a synthetic
/// no-start outcome so the same "arm only when queue is non-empty" guard and
/// single-backstop coalescing apply.
pub async fn arm_slow_idle_queue_backstop_if_queue_nonempty(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    reason: &'static str,
) -> bool {
    arm_event_backstop_after_no_start_if_queue_nonempty(
        shared,
        provider,
        channel_id,
        IdleQueueKickoffChannelOutcome { started: false },
        reason,
    )
    .await
}

pub fn emit_idle_queue_backstop_warn(
    provider: &ProviderKind,
    channel_id: Option<ChannelId>,
    reason: &'static str,
    backlog_units: usize,
    cause: &'static str,
) {
    #[cfg(any(test, feature = "test-support"))]
    IDLE_QUEUE_BACKSTOP_FIRES_FOR_TESTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    tracing::warn!(
        target: IDLE_QUEUE_BACKSTOP_WARN_TARGET,
        provider = provider.as_str(),
        channel_id = channel_id.map(|id| id.get()).unwrap_or(0),
        all_channels = channel_id.is_none(),
        reason,
        backlog_units,
        cause,
        "Idle queue slow backstop fired; the turn-completion event path should normally drain before this"
    );
}

async fn idle_queue_backstop_backlog_units_all(
    shared: &SharedData,
    provider: &ProviderKind,
) -> usize {
    shared
        .mailboxes
        .snapshot_all()
        .await
        .into_iter()
        .map(|(channel_id, snapshot)| {
            idle_queue_backstop_backlog_units(shared, provider, channel_id, &snapshot)
        })
        .sum()
}

/// Hands schedules taken from a slot (`coalesced`) to the channel's owner as its wake.
fn wake_coalesced(shared: &Arc<SharedData>, channel_id: ChannelId, coalesced: bool) {
    if coalesced {
        #[cfg(unix)]
        (shared.router_ports.owner_wake)(shared, channel_id);
    }
}

/// Takes the requests received before the owner check; once the owner holds the channel they are
/// its wake. Requests arriving during the check stay for the slot's release to evaluate.
async fn owner_took(shared: &Arc<SharedData>, channel_id: ChannelId, slot: &BackstopSlot) -> bool {
    let coalesced = slot.consume_requests();
    let owned = owned(shared, channel_id).await;
    #[cfg(any(test, feature = "test-support"))]
    hook_tests::owner_answered_for_tests(channel_id, owned).await;
    if owned {
        wake_coalesced(shared, channel_id, coalesced);
    }
    owned
}

async fn run_single_slow_idle_queue_backstop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    reason: &'static str,
    slot: &BackstopSlot,
    wait_for_trigger: bool,
) -> Option<IdleQueueBackstopRearm> {
    let timed_out = if wait_for_trigger {
        #[cfg(any(test, feature = "test-support"))]
        cancel_backstop_test_support::set_backstop_waiting(channel_id, true);
        let timed_out = tokio::select! {
            _ = tokio::time::sleep(DEFERRED_IDLE_QUEUE_BACKSTOP_DELAY) => true,
            _ = slot.wake.notified() => false,
        };
        #[cfg(any(test, feature = "test-support"))]
        cancel_backstop_test_support::set_backstop_waiting(channel_id, false);
        timed_out
    } else {
        false
    };
    // This snapshot evaluates all requests received before it; newer requests remain pending.
    if owner_took(shared, channel_id, slot).await {
        return None;
    }
    let snapshot = super::mailbox_snapshot(shared.as_ref(), channel_id).await;
    let backlog_units =
        idle_queue_backstop_backlog_units(shared.as_ref(), provider, channel_id, &snapshot);
    if backlog_units == 0 || idle_queue_snapshot_blocked_by_live_turn(&snapshot) {
        // No idle start is due. The queued-only lane may still paste; it never reclaims an anchor.
        match queued_reach(None, shared.as_ref(), provider, channel_id, &snapshot).await {
            QueuedReach::Ready => {
                if timed_out {
                    let queue_len = snapshot.intervention_queue.len();
                    tracing::info!(
                        target: IDLE_QUEUE_BACKSTOP_WARN_TARGET,
                        provider = provider.as_str(),
                        channel_id = channel_id.get(),
                        reason,
                        queue_len,
                        cause = "queued_busy_backstop",
                        "Idle queue slow backstop offers the first ready input to the busy TUI"
                    );
                }
                kick_queued_only_channel_if_context_available(shared, provider, channel_id, reason)
                    .await;
            }
            QueuedReach::Wait => {}
            QueuedReach::Closed | QueuedReach::NoCandidate => return None,
        }
    } else {
        if timed_out {
            emit_idle_queue_backstop_warn(
                provider,
                Some(channel_id),
                reason,
                backlog_units,
                "channel_backstop",
            );
        }
        let may_kick = !idle_queue_snapshot_blocked_by_cancelled_anchor(&snapshot)
            || release_cancelled_backstop_anchor(shared, provider, channel_id, &snapshot).await;
        if may_kick {
            let kickoff =
                kick_idle_queue_channel_if_context_available(shared, provider, channel_id, reason);
            #[cfg(any(test, feature = "test-support"))]
            let kickoff = queue_dispatch::kickoff::cancel_backstop_test_support::with_origin(
                "idle_queue_backstop",
                kickoff,
            );
            let _ = kickoff.await;
        }
    }

    // A reported start can still have re-preserved the message at the hosted-TUI gate, and the
    // owner may have taken the channel meanwhile.
    if owner_took(shared, channel_id, slot).await {
        return None;
    }
    let snapshot = super::mailbox_snapshot(shared.as_ref(), channel_id).await;
    let mut backlog_units =
        idle_queue_backstop_backlog_units(shared.as_ref(), provider, channel_id, &snapshot);
    if backlog_units == 0 || idle_queue_snapshot_blocked_by_live_turn(&snapshot) {
        // Whatever the paste left behind is judged afresh, not by what it reported.
        backlog_units = queued_lane_backlog_units(shared, provider, channel_id, &snapshot).await;
        if backlog_units == 0 {
            return None;
        }
    }
    Some(IdleQueueBackstopRearm { backlog_units })
}

async fn run_slow_idle_queue_backstop_loop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    reason: &'static str,
    slot: &Arc<BackstopSlot>,
    backlog_guard: &mut DeferredHookBacklogGuard,
) {
    let mut wait_for_trigger = true;
    loop {
        let rearm = run_single_slow_idle_queue_backstop(
            shared,
            provider,
            channel_id,
            reason,
            slot,
            wait_for_trigger,
        )
        .await;
        #[cfg(any(test, feature = "test-support"))]
        {
            slot.complete_requests();
            cancel_backstop_test_support::completed_cycle(channel_id);
        }
        if let Some(rearm) = rearm {
            tracing::debug!(
                channel_id = channel_id.get(),
                backlog_units = rearm.backlog_units,
                "Idle queue slow backstop remains armed"
            );
            wait_for_trigger = true;
            continue;
        }
        #[cfg(any(test, feature = "test-support"))]
        cancel_backstop_test_support::pause_before_shutdown(channel_id).await;
        if backlog_guard.release() {
            break;
        }
        // A request racing shutdown belongs to this task and needs a fresh evaluation now.
        wait_for_trigger = false;
    }
}

fn schedule_single_slow_idle_queue_backstop(
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel_id: ChannelId,
    reason: &'static str,
    backlog_units: usize,
) -> bool {
    let slot = match shared.restart.deferred_hook_channels.entry(channel_id) {
        dashmap::mapref::entry::Entry::Occupied(entry) => {
            entry.get().request(false, None);
            tracing::debug!(
                provider = provider.as_str(),
                channel_id = channel_id.get(),
                reason,
                backlog_units,
                "Idle queue slow backstop already active for channel; coalescing event-path no-start"
            );
            return false;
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
    super::task_supervisor::spawn_observed("event_idle_queue_backstop", async move {
        run_slow_idle_queue_backstop_loop(
            &shared,
            &provider,
            channel_id,
            reason,
            &slot,
            &mut backlog_guard,
        )
        .await;
    });
    true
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
            "Idle queue completion listener: Discord REST credentials unavailable; full reconcile deferred to slow backstop"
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
                    let channel = event.channel_id;
                    if let Some(mailbox) = shared.mailbox_peek(channel)
                        && let Ok(snapshot) = mailbox.try_snapshot().await
                        && idle_queue_snapshot_blocked_by_cancelled_anchor(&snapshot)
                        && let Some(token) = &snapshot.cancel_token
                    {
                        if event.turn_id.is_none_or(|id| {
                            snapshot.active_user_message_id.map(|msg| msg.get()) == Some(id)
                        }) && !token.is_completion_cleanup()
                        {
                            super::zombie_foreground_release::resume_cancelled(
                                &shared, &provider, channel, token,
                            )
                            .await;
                        }
                    } else {
                        let reason = "turn_completion_event";
                        let outcome = kick_idle_queue_channel_if_context_available(
                            &shared, &provider, channel, reason,
                        )
                        .await;
                        arm_event_backstop_after_no_start_if_queue_nonempty(
                            &shared, &provider, channel, outcome, reason,
                        )
                        .await;
                    }
                    #[cfg(any(test, feature = "test-support"))]
                    cancel_backstop_test_support::listener_event_completed(event.channel_id);
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    emit_idle_queue_backstop_warn(
                        &provider,
                        None,
                        "turn_completion_event_lagged",
                        skipped as usize,
                        "broadcast_lagged_full_reconcile",
                    );
                    let _ = reconcile_all_ready_idle_queues(
                        &shared,
                        &provider,
                        "turn_completion_event_lagged",
                    )
                    .await;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    tracing::error!(
                        target: IDLE_QUEUE_BACKSTOP_WARN_TARGET,
                        provider = provider.as_str(),
                        "Turn-completion event bus closed; idle queue listener is falling back to the slow reconcile backstop"
                    );
                    loop {
                        tokio::time::sleep(DEFERRED_IDLE_QUEUE_BACKSTOP_DELAY).await;
                        let backlog_units =
                            idle_queue_backstop_backlog_units_all(shared.as_ref(), &provider).await;
                        if backlog_units > 0 {
                            emit_idle_queue_backstop_warn(
                                &provider,
                                None,
                                "turn_completion_event_bus_closed",
                                backlog_units,
                                "broadcast_closed_full_reconcile",
                            );
                        }
                        let _ = reconcile_all_ready_idle_queues(
                            &shared,
                            &provider,
                            "turn_completion_event_bus_closed",
                        )
                        .await;
                    }
                }
            }
        }
    });
}

#[cfg(any(test, feature = "test-support"))]
pub fn idle_queue_backstop_fires_for_tests() -> usize {
    IDLE_QUEUE_BACKSTOP_FIRES_FOR_TESTS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(any(test, feature = "test-support"))]
pub fn idle_queue_backstop_delay_for_tests() -> std::time::Duration {
    DEFERRED_IDLE_QUEUE_BACKSTOP_DELAY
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
        if direct || owned(&shared, channel_id).await {
            // A schedule coalesced here after the owner took the channel is a new event: it wakes
            // the owner, until the slot is released with none left.
            loop {
                wake_coalesced(&shared, channel_id, slot.consume_requests());
                if backlog_guard.release() {
                    #[cfg(any(test, feature = "test-support"))]
                    slot.complete_requests();
                    return;
                }
            }
        }

        let outcome =
            kick_idle_queue_channel_if_context_available(&shared, &provider, channel_id, reason)
                .await;
        #[cfg(any(test, feature = "test-support"))]
        slot.complete_requests();
        if outcome.started && profile.wakes_existing_task() && backlog_guard.release() {
            return;
        }
        run_slow_idle_queue_backstop_loop(
            &shared,
            &provider,
            channel_id,
            reason,
            &slot,
            &mut backlog_guard,
        )
        .await;
    });
}
