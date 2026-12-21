use super::*;
pub(in crate::services::discord) mod backstop;
pub mod held_sources;
pub mod human_input;
pub mod input_owner;
#[cfg(any(test, feature = "test-support"))]
pub use input_owner::admission as input_admission;
pub mod retained_notice;
pub(in crate::services) use backstop::BackstopSlot;
pub use backstop::spawn_turn_completion_idle_queue_listener;
#[cfg(any(test, feature = "test-support"))]
pub use backstop::{
    BackstopSlot as BackstopSlotForTests, DEFERRED_IDLE_QUEUE_KICKOFF_INITIAL_DELAY,
    deferred_idle_queue_initial_presleep, emit_idle_queue_backstop_warn,
    hook_tests as backstop_hooks_for_tests, idle_queue_backstop_backlog_units,
};
pub use backstop::{
    DEFERRED_IDLE_QUEUE_BACKSTOP_DELAY, arm_event_backstop_after_no_start_if_queue_nonempty,
    arm_slow_idle_queue_backstop_if_queue_nonempty, schedule_deferred_idle_queue_kickoff,
    schedule_deferred_idle_queue_kickoff_immediate,
};
#[cfg(any(test, feature = "test-support"))]
pub use backstop::{idle_queue_backstop_delay_for_tests, idle_queue_backstop_fires_for_tests};

#[cfg(any(test, feature = "test-support"))]
#[path = "queue_io/cancel_reclaim_support_test.rs"]
pub mod cancel_backstop_test_support;

pub(super) mod auto_queue_eligibility;
pub mod decision_drain;
pub mod queued_head_inject;
pub mod transport;
mod turn_admission;
#[cfg(all(unix, any(test, feature = "test-support")))]
pub mod v2_cold_fixture_test_support;
pub mod waiting_inputs;
use queue_dispatch::kickoff::{KickoffLane, kickoff_queue_channel};
use transport::QueueTransport;
#[cfg(any(test, feature = "test-support"))]
pub use turn_admission::mailbox_recovery_kickoff;
pub use turn_admission::{
    input_persistence_refusal_notice, mailbox_enqueue_live_intervention,
    mailbox_enqueue_observed_intervention, mailbox_try_start_turn_adopting,
    mailbox_try_start_turn_behind_queue, mailbox_try_start_turn_kinded_with_feedback,
    mailbox_try_start_turn_unless_released,
};

pub use input_owner::ingress::EnqueueCustody;
use input_owner::ingress::commit_in_custody;

tokio::task_local! {
    static SUPPRESS_POST_ENQUEUE_IDLE_QUEUE_KICK: bool;
}

#[cfg(any(test, feature = "test-support"))]
#[path = "queue_io/idle_queue_kick_hook_test_support.rs"]
mod idle_queue_kick_hook_tests;
#[cfg(any(test, feature = "test-support"))]
pub use idle_queue_kick_hook_tests::{
    IdleQueueKickHookResetForTests, set_idle_queue_kick_hook_for_tests,
};

#[cfg(unix)]
async fn waiting_native_owner(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<Option<std::sync::Arc<super::native_owners::ChannelOwner>>, String> {
    if *provider != ProviderKind::Claude {
        return Ok(None);
    }
    let owners = shared.restart.native_channel_owners.get();
    if !crate::services::tui_o::writer::host::channel_accepts(channel.get())
        && !owners.is_some_and(|owners| owners.knows(channel.get()))
    {
        return Ok(None);
    }
    owners
        .ok_or_else(|| "native channel owner not active".to_owned())?
        .channel(channel.get())
        .await
        .map(Some)
}

pub async fn mailbox_cancel_queued_primary_message(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    message_id: MessageId,
) -> CancelQueuedMessageResult {
    cancel_queued_primary_message_with_audit(shared, provider, channel_id, message_id)
        .await
        .0
}

pub async fn cancel_queued_primary_message_with_audit(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    message_id: MessageId,
) -> (CancelQueuedMessageResult, Vec<u64>) {
    let mailbox = match waiting_inputs::load_waiting_queue(shared, provider, channel_id).await {
        Ok(mailbox) => mailbox,
        Err(error) => {
            return (
                CancelQueuedMessageResult {
                    removed: None,
                    queue_exit_events: Vec::new(),
                    persistence_error: Some(error),
                },
                Vec::new(),
            );
        }
    };
    let cancel = mailbox.cancel_queued_primary_message(
        crate::services::turn_orchestrator::QueuedCancelTarget::SingleSelection(message_id),
        queue_persistence_context(shared, provider, channel_id),
    );
    #[cfg(unix)]
    let result = match async {
        let owner = waiting_native_owner(shared, provider, channel_id).await?;
        let mut store = match &owner {
            Some(owner) => Some(owner.lock().await),
            None => None,
        };
        if let Some(store) = store.as_mut() {
            store
                .revoke_waiting_reservation(&mailbox, Some(message_id.get()))
                .await
                .map_err(|error| format!("{error:?}"))?;
        }
        Ok::<_, String>(cancel.await)
    }
    .await
    {
        Ok(result) => result,
        Err(error) => {
            return (
                CancelQueuedMessageResult {
                    removed: None,
                    queue_exit_events: Vec::new(),
                    persistence_error: Some(error),
                },
                Vec::new(),
            );
        }
    };
    #[cfg(not(unix))]
    let result = cancel.await;
    super::receipt_settle::settle_v2_drops(
        shared.pg_pool.as_ref(),
        &mailbox,
        provider.as_str(),
        channel_id,
    )
    .await;
    apply_queue_exit_feedback(shared, channel_id, &result.queue_exit_events).await;
    let audit_missing =
        waiting_inputs::record_cancelled(shared, channel_id, &result.queue_exit_events).await;
    (result, audit_missing)
}

pub(in crate::services::discord) async fn clear_exited_early(
    shared: &SharedData,
    channel: ChannelId,
    events: &[&crate::services::turn_orchestrator::QueueExitEvent],
) {
    // Collect the IDs before awaiting to keep callers' spawned futures Send.
    let mut ids = Vec::new();
    for event in events {
        ids.push(event.intervention.message_id);
        ids.extend(event.intervention.source_message_ids.iter().copied());
    }
    ids.sort_unstable();
    ids.dedup();
    clear_discarded_early(shared, channel, &ids).await;
}

pub async fn clear_discarded_early(shared: &SharedData, channel: ChannelId, ids: &[MessageId]) {
    #[cfg(unix)]
    Box::pin(input_owner::early_pending::clear_left(
        shared,
        channel,
        ids.iter().copied(),
        "queue_exit_accept_pending",
    ))
    .await;
    #[cfg(not(unix))]
    let _ = (shared, channel, ids);
}

pub struct CancelledInput {
    pub author: u64,
    pub id: u64,
    pub text: String,
}

#[derive(Default)]
pub struct CancelAllReport {
    pub queued: Vec<CancelledInput>,
    pub retained: Vec<CancelledInput>,
    pub uncertain: usize,
    pub kept: usize,
    pub error: Option<String>,
    pub count_unknown: bool,
    pub audit_missing: Vec<u64>,
    /// Named injection reservations without an original input to confirm or audit yet.
    pub unconfirmed_reservations: Vec<u64>,
    pub continuation_cancelled: bool,
}

pub async fn mailbox_cancel_all_waiting(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> CancelAllReport {
    // An unadopted V2 file is adopted first so its waiting inputs clear like an adopted queue's.
    let (mailbox, _) = match waiting_inputs::adopt_waiting_queue(shared, provider, channel_id).await
    {
        Ok(adopted) => adopted,
        Err(error) => {
            return CancelAllReport {
                error: Some(error),
                count_unknown: true,
                ..Default::default()
            };
        }
    };
    let clear =
        mailbox.v2_request(|slot| slot.as_mut().map(|owner| owner.clear_waiting()).transpose());
    #[cfg(unix)]
    let cleared = async {
        let owner = waiting_native_owner(shared, provider, channel_id).await?;
        let mut store = match &owner {
            Some(owner) => Some(owner.lock().await),
            None => None,
        };
        if let Some(store) = store.as_mut() {
            store
                .revoke_waiting_reservation(&mailbox, None)
                .await
                .map_err(|error| format!("{error:?}"))?;
        }
        clear.await
    }
    .await;
    #[cfg(not(unix))]
    let cleared = clear.await;
    let (mut report, events) = match cleared {
        Ok(Some(result)) => {
            let (now, instant) = (std::time::SystemTime::now(), std::time::Instant::now());
            let events = result
                .queued
                .iter()
                .chain(&result.retained)
                .cloned()
                .map(|item| QueueExitEvent {
                    intervention:
                        crate::services::turn_orchestrator::pending_queue_item_to_intervention(
                            item, now, instant,
                        ),
                    kind: QueueExitKind::Cancelled,
                })
                .collect::<Vec<_>>();
            let input =
                |item: crate::services::turn_orchestrator::PendingQueueItem| CancelledInput {
                    author: item.author_id,
                    id: item.message_id,
                    text: item.text,
                };
            (
                CancelAllReport {
                    queued: result.queued.into_iter().map(input).collect(),
                    retained: result.retained.into_iter().map(input).collect(),
                    uncertain: result.uncertain,
                    kept: result.kept,
                    continuation_cancelled: result.continuation_cancelled,
                    ..Default::default()
                },
                events,
            )
        }
        Ok(None) => {
            let result = match mailbox
                .discard_waiting_or_refused(queue_persistence_context(shared, provider, channel_id))
                .await
            {
                Ok(result) => result,
                Err(error) => {
                    return CancelAllReport {
                        error: Some(format!("mailbox: {error:?}")),
                        count_unknown: true,
                        ..Default::default()
                    };
                }
            };
            let mut ids = result.discarded_message_ids;
            ids.sort_unstable();
            ids.dedup();
            let originals: Vec<_> = (ids.iter())
                .map(|id| (*id, waiting_inputs::original(&result.removed_inputs, *id)))
                .collect();
            let queued = (originals.iter())
                .map(|(id, original)| CancelledInput {
                    author: original.as_ref().map_or(0, |i| i.author_id.get()),
                    id: id.get(),
                    text: original
                        .as_ref()
                        .map_or_else(|| "전달 직전 입력(본문 없음)".into(), |i| i.text.clone()),
                })
                .collect();
            let unconfirmed_reservations = originals
                .iter()
                .filter(|(_, original)| original.is_none())
                .map(|(id, _)| id.get())
                .collect();
            let events = (originals.into_iter())
                .filter_map(|(_, original)| original)
                .map(|intervention| QueueExitEvent {
                    intervention,
                    kind: QueueExitKind::Cancelled,
                })
                .collect();
            let failed = &result.persistence.failed;
            (
                CancelAllReport {
                    queued,
                    kept: result
                        .persistence
                        .not_waiting
                        .iter()
                        .copied()
                        .collect::<std::collections::BTreeSet<_>>()
                        .len(),
                    error: (!failed.is_empty())
                        .then(|| format!("저장 실패: {}", failed.join(", "))),
                    count_unknown: result.persistence.count_unknown,
                    unconfirmed_reservations,
                    ..Default::default()
                },
                events,
            )
        }
        Err(error) => {
            return CancelAllReport {
                error: Some(error),
                count_unknown: true,
                ..Default::default()
            };
        }
    };
    super::receipt_settle::settle_v2_drops(
        shared.pg_pool.as_ref(),
        &mailbox,
        provider.as_str(),
        channel_id,
    )
    .await;
    apply_queue_exit_feedback(shared, channel_id, &events).await;
    report.audit_missing = waiting_inputs::record_cancelled(shared, channel_id, &events).await;
    report
}

pub async fn with_post_enqueue_idle_queue_kick_suppressed<F>(future: F) -> F::Output
where
    F: std::future::Future,
{
    SUPPRESS_POST_ENQUEUE_IDLE_QUEUE_KICK
        .scope(true, future)
        .await
}

fn post_enqueue_idle_queue_kick_suppressed() -> bool {
    SUPPRESS_POST_ENQUEUE_IDLE_QUEUE_KICK
        .try_with(|suppressed| *suppressed)
        .unwrap_or(false)
}

fn race_loss_requeue_snapshot_has_active_holder(snapshot: &ChannelMailboxSnapshot) -> bool {
    snapshot.cancel_token.is_some()
        || snapshot.active_request_owner.is_some()
        || snapshot.active_user_message_id.is_some()
}

fn race_loss_requeue_snapshot_has_idle_kickable_backlog(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) -> bool {
    !race_loss_requeue_snapshot_has_active_holder(snapshot)
        && idle_queue_snapshot_has_kickable_backlog(shared, provider, channel_id, snapshot)
}

pub fn schedule_race_loss_requeue_post_enqueue_idle_recheck(
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel_id: ChannelId,
) {
    super::task_supervisor::spawn_observed("race_loss_requeue_idle_recheck", async move {
        // A race-loss recheck is an edge-trigger, not competing transition
        // authority — so it must not park in the transition lock's waiter queue.
        //
        // #5170 B: `tokio::sync::Mutex` hands a released permit straight to the
        // head of its waiter queue and only returns it to the free-permit
        // counter once that queue is empty, while `try_lock_owned()` consults
        // the free-permit counter alone. One blocking waiter parked here
        // therefore makes every non-blocking acquirer fail for as long as this
        // task waits — including intake
        // (`turn_start::try_intake_runtime_transition_after_redirect`) and the
        // kickoff dequeue gate (`idle_queue_take_next_soft_if_ready`). #4794's
        // `lock_owned().await` was meant to coalesce this recheck behind the
        // live transition; instead it starved the very kickoff it was about to
        // perform, and each starved intake requeued and spawned another waiter
        // here. Not owning the transition means not owning an edge: defer to
        // the slow fail-open backstop, the same treatment the finalize epilogue
        // transition fence already gives a transition-owned channel.
        let Ok(transition_guard) = shared
            .session_transition_locks
            .lock(channel_id)
            .try_lock_owned()
        else {
            tracing::debug!(
                provider = provider.as_str(),
                channel_id = channel_id.get(),
                "Deferred drain: session transition owns channel; race-loss requeue recheck defers to the slow backstop"
            );
            arm_slow_idle_queue_backstop_if_queue_nonempty(
                &shared,
                &provider,
                channel_id,
                "race_loss_requeue_transition_busy",
            )
            .await;
            return;
        };

        let snapshot = super::mailbox_snapshot(&shared, channel_id).await;
        if !race_loss_requeue_snapshot_has_idle_kickable_backlog(
            &shared, &provider, channel_id, &snapshot,
        ) {
            tracing::debug!(
                provider = provider.as_str(),
                channel_id = channel_id.get(),
                active_holder = race_loss_requeue_snapshot_has_active_holder(&snapshot),
                queue_len = snapshot.intervention_queue.len(),
                "Deferred drain: race-loss requeue post-enqueue recheck found no idle kickable backlog"
            );
            // The paste takes the transition itself, so the one held here is released first.
            drop(transition_guard);
            let reason = "race_loss_requeue_queued_head";
            auto_queue_eligibility::run_queued_lane(
                &shared, &provider, channel_id, &snapshot, reason,
            )
            .await;
            return;
        }

        drop(transition_guard);
        let outcome = kick_idle_queue_channel_if_context_available(
            &shared,
            &provider,
            channel_id,
            "race_loss_requeue_idle_recheck",
        )
        .await;
        arm_event_backstop_after_no_start_if_queue_nonempty(
            &shared,
            &provider,
            channel_id,
            outcome,
            "race_loss_requeue_idle_recheck",
        )
        .await;
    });
}

/// A resumed writer wakes its V2 owner even while a foreground turn holds the channel.
pub fn schedule_writer_ready_queue_kick(
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel_id: ChannelId,
) {
    super::task_supervisor::spawn_observed("writer_ready_queue_kick", async move {
        #[cfg(unix)]
        match input_owner::ingress::installed(&shared.mailbox(channel_id)).await {
            Ok(true) => {
                (shared.router_ports.owner_wake)(&shared, channel_id);
                return;
            }
            Err(error) => {
                tracing::warn!(channel_id = channel_id.get(), %error, "writer-ready queue owner unavailable");
                return;
            }
            Ok(false) => {}
        }
        schedule_post_enqueue_idle_queue_kick(shared, provider, channel_id);
    });
}

pub fn schedule_post_enqueue_idle_queue_kick(
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel_id: ChannelId,
) {
    if post_enqueue_idle_queue_kick_suppressed() {
        tracing::debug!(
            provider = provider.as_str(),
            channel_id = channel_id.get(),
            "Deferred drain: suppressed post-enqueue idle snapshot kick for race-loss requeue"
        );
        return;
    }

    // #4048 S3 enqueue-then-check closes the lost-wakeup window that remains
    // after subscribe-then-snapshot on the completion listener: a turn can
    // publish/release before this enqueue is durable, so the event listener's
    // snapshot legitimately sees an empty queue. Once persistence succeeds, the
    // spawned task mirrors the listener by taking a fresh mailbox snapshot and
    // kicking immediately when no real active turn owns the channel. Spawning
    // keeps the dispatch future acyclic: the kick path can re-enter
    // `handle_text_message`, whose race-loss branch can enqueue again. The drain
    // is idempotent: actor-serialized dequeue plus the foreground guard prevent
    // double-starts when older race-loss compensation also schedules a kick.
    super::task_supervisor::spawn_observed("post_enqueue_idle_queue_kick", async move {
        let snapshot = super::mailbox_snapshot(&shared, channel_id).await;
        if idle_queue_snapshot_has_kickable_backlog(&shared, &provider, channel_id, &snapshot) {
            let outcome = kick_idle_queue_channel_if_context_available(
                &shared,
                &provider,
                channel_id,
                "post_enqueue_idle_snapshot",
            )
            .await;
            arm_event_backstop_after_no_start_if_queue_nonempty(
                &shared,
                &provider,
                channel_id,
                outcome,
                "post_enqueue_idle_snapshot",
            )
            .await;
        } else {
            // A real turn holds the channel: only the busy-TUI paste may still run.
            let reason = "post_enqueue_queued_head";
            auto_queue_eligibility::run_queued_lane(
                &shared, &provider, channel_id, &snapshot, reason,
            )
            .await;
        }
        #[cfg(any(test, feature = "test-support"))]
        cancel_backstop_test_support::post_enqueue_snapshot_finished(
            channel_id,
            snapshot.intervention_queue.len(),
        );
    });
}

pub(in crate::services::discord) fn kick_after_transition(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    reason: &'static str,
) {
    if !shared.restart.queue_transition_waiters.insert(channel) {
        return;
    }
    let shared = Arc::clone(shared);
    let provider = provider.clone();
    super::task_supervisor::spawn_observed("queue_transition_released", async move {
        let Some(transport) = QueueTransport::from_runtime(&shared) else {
            shared.restart.queue_transition_waiters.remove(&channel);
            return;
        };
        let transition = shared.session_transition_locks.lock(channel);
        let guard = transition.lock_owned().await;
        shared.restart.queue_transition_waiters.remove(&channel);
        drop(guard);
        kick_with_transport(
            &transport,
            &shared,
            &provider,
            channel,
            reason,
            KickoffLane::Idle,
        )
        .await;
    });
}

pub async fn kick_idle_queue_channel_if_context_available(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    reason: &'static str,
) -> IdleQueueKickoffChannelOutcome {
    kick_queue_channel_if_context_available(shared, provider, channel_id, reason, KickoffLane::Idle)
        .await
}

/// The queued-only lane's kick: it may paste the first ready input into a busy TUI and nothing
/// else, so it never reports a started turn.
pub async fn kick_queued_only_channel_if_context_available(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    reason: &'static str,
) {
    let lane = KickoffLane::QueuedOnly(reason);
    kick_queue_channel_if_context_available(shared, provider, channel_id, reason, lane).await;
}

async fn kick_queue_channel_if_context_available(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    reason: &'static str,
    lane: KickoffLane,
) -> IdleQueueKickoffChannelOutcome {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(outcome) = idle_queue_kick_hook_tests::idle_queue_kick_hook_outcome_for_tests(
        shared.clone(),
        provider.clone(),
        channel_id,
        reason,
    )
    .await
    {
        return outcome;
    }

    let Some(transport) = QueueTransport::from_runtime(shared) else {
        tracing::debug!(
            provider = provider.as_str(),
            channel_id = channel_id.get(),
            reason,
            "Deferred drain: Discord REST credentials unavailable; preserving queued work for the slow backstop"
        );
        return IdleQueueKickoffChannelOutcome::default();
    };

    kick_with_transport(&transport, shared, provider, channel_id, reason, lane).await
}

async fn kick_with_transport(
    transport: &QueueTransport<'_>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    reason: &'static str,
    lane: KickoffLane,
) -> IdleQueueKickoffChannelOutcome {
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(
        "  [{ts}] 🚀 Deferred drain: one-shot kick for channel {} ({reason})",
        channel_id
    );
    let deps = transport.intake_deps(shared);
    let kickoff = async {
        match lane {
            KickoffLane::Idle => {
                super::kickoff_idle_queue_channel(&deps, provider, channel_id).await
            }
            lane => kickoff_queue_channel(&deps, provider, channel_id, lane).await,
        }
    };
    #[cfg(any(test, feature = "test-support"))]
    let kickoff =
        queue_dispatch::kickoff::cancel_backstop_test_support::with_origin(reason, kickoff);
    kickoff.await
}

#[cfg(test)]
#[path = "queue_io/ledger_settlement_tests.rs"]
mod ledger_settlement_tests;

#[cfg(test)]
#[path = "queue_io/idle_queue_tests.rs"]
mod presleep_tests;
