use super::busy_followup_retry_store::{RetryClass, auto_pick, input_class};
use super::*;
use crate::services::turn_orchestrator::registry_purge::retry_while_closed;
use crate::services::turn_orchestrator::{QueueIdentity, TakeHeadCondition};

pub(super) mod busy_followup_retry;
#[cfg(unix)]
pub(super) mod canary_workspace;
pub(super) mod kickoff;

#[cfg(test)]
pub(in crate::services::discord) mod input_effect_tests;

#[cfg(all(feature = "test-support", not(test)))]
const _: fn() = || {
    use crate::services::discord::busy_followup_retry_store::sweep_test_support as s;
    let with_root: fn(fn()) = s::with_root;
    let _ = (
        s::legacy,
        with_root,
        s::save_in_root,
        s::load_in_root,
        s::sweep_expired_in_root_at,
    );
};

type DispatchLeaseHandle = Arc<crate::services::turn_orchestrator::DispatchLease>;

/// A confirmed active queued execution releases queue custody UI without restarting its turn view.
pub(super) async fn settle_executed_queued_intake(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    intervention: &Intervention,
    source: &'static str,
) {
    for owner in intervention.source_message_queued_generations() {
        for emoji in queue_reactions::QUEUE_PENDING_REACTION_EMOJIS {
            queue_marker::note_removed_queued_generation(
                shared,
                http,
                channel_id,
                owner.message_id,
                emoji,
                owner.queued_generation,
                source,
            )
            .await;
        }
    }
    if let Some(card) = shared
        .remove_queued_placeholder(channel_id, intervention.message_id)
        .await
        && let QueuedCardDisposition::Released(teardown) = queued_card_gate::release_or_rekey(
            shared,
            channel_id,
            card,
            &intervention.source_message_ids,
        )
        .await
    {
        let _ = queued_card_gate::teardown_delete(http, shared, teardown).await;
    }
    let drained = gateway::drain_merged_queued_placeholders(
        shared,
        channel_id,
        intervention.message_id,
        &intervention.source_message_ids,
    )
    .await;
    for teardown in drained {
        let card = teardown.card();
        let result = queued_card_gate::teardown_delete(http, shared, teardown).await;
        crate::services::observability::emit_relay_delete_result(
            provider.as_str(),
            channel_id.get(),
            card.get(),
            source,
            "delete_nonterminal",
            &result,
        );
    }
}

pub(super) fn persistence_context(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> crate::services::turn_orchestrator::QueuePersistenceContext {
    crate::services::turn_orchestrator::QueuePersistenceContext::new(
        provider,
        &shared.token_hash,
        shared
            .dispatch
            .role_overrides
            .get(&channel_id)
            .map(|override_id| override_id.value().get()),
    )
}

pub(super) fn log_kickoff_rejected_restore(provider: &ProviderKind, channel_id: ChannelId) {
    tracing::error!(
        provider = provider.as_str(),
        channel_id = channel_id.get(),
        "KICKOFF: queued admission failed to restore dequeued head"
    );
}

/// Outcome of `mailbox_enqueue_intervention`: exposes both the enqueue
/// success and whether the incoming intervention was merged into the previous
/// queue entry, so callers can pick a different reaction emoji for merged
/// vs standalone queue entries (#1190 follow-up).
#[derive(Clone, Debug, Default)]
pub struct MailboxEnqueueOutcome {
    pub(super) enqueued: bool,
    pub(super) merged: bool,
    /// #2728: present iff `enqueued == false`. Identifies which guard
    /// (source-id dedup / last-item dedup / actor unreachable) produced the
    /// refusal so callers can surface it in producer-exit diagnostics.
    pub(super) refusal_reason: Option<crate::services::turn_orchestrator::EnqueueRefusalReason>,
    pub(super) persistence_error: Option<String>,
    /// The V2 owner holds the original and its ticket unconfirmed; `persistence_error` names it.
    pub(super) owner_pending: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AutomaticQueueProgression {
    Empty,
    BlockedByCappedRetries,
    /// A retry record that cannot be read: its input is neither run nor passed over.
    BlockedByUnreadableRetryState,
    Eligible(MessageId),
}

fn progression_of(class: RetryClass, message_id: MessageId) -> AutomaticQueueProgression {
    match class {
        RetryClass::Ready => AutomaticQueueProgression::Eligible(message_id),
        RetryClass::Parked => AutomaticQueueProgression::BlockedByCappedRetries,
        RetryClass::Unavailable(_) => AutomaticQueueProgression::BlockedByUnreadableRetryState,
    }
}

pub(super) fn automatic_progression(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    snapshot: &ChannelMailboxSnapshot,
) -> AutomaticQueueProgression {
    if !crate::services::agent_recovery::allows_cli_turn_for_provider(
        &channel_id.get().to_string(),
        provider,
    ) {
        return AutomaticQueueProgression::Empty;
    }
    let soft: Vec<&Intervention> = snapshot
        .intervention_queue
        .iter()
        .filter(|intervention| intervention.mode == InterventionMode::Soft)
        .collect();
    let classes: Vec<RetryClass> = soft
        .iter()
        .map(|intervention| input_class(provider, channel_id, intervention))
        .collect();
    if let Some(index) = auto_pick(&classes) {
        return AutomaticQueueProgression::Eligible(soft[index].message_id);
    }
    if classes
        .iter()
        .any(|class| matches!(class, RetryClass::Unavailable(_)))
    {
        return AutomaticQueueProgression::BlockedByUnreadableRetryState;
    }
    if let Some((marker, _)) =
        crate::services::turn_orchestrator::load_channel_pending_dispatch_marker(
            provider,
            &shared.token_hash,
            channel_id,
        )
    {
        let class = input_class(provider, channel_id, &marker);
        return progression_of(class, marker.message_id);
    }
    if snapshot.intervention_queue.is_empty() {
        AutomaticQueueProgression::Empty
    } else {
        AutomaticQueueProgression::BlockedByCappedRetries
    }
}

/// Whether a just-taken input stopped being runnable between selection and take.
pub(super) fn intervention_became_capped(
    provider: &ProviderKind,
    channel_id: ChannelId,
    intervention: &Intervention,
) -> bool {
    input_class(provider, channel_id, intervention) != RetryClass::Ready
}

#[derive(Debug, Default)]
pub(super) struct MailboxTakeNextSoftOutcome {
    pub(super) selection_stale: bool,
    pub(super) intervention: Option<Intervention>,
    pub(super) dispatch_lease: Option<DispatchLeaseHandle>,
    pub(super) has_more: bool,
    pub(super) persistence_error: Option<String>,
}

impl MailboxTakeNextSoftOutcome {
    pub(super) fn into_intervention(
        self,
    ) -> Option<(Intervention, bool, Option<DispatchLeaseHandle>)> {
        self.intervention
            .map(|intervention| (intervention, self.has_more, self.dispatch_lease))
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(super) async fn mailbox_take_next_soft_intervention(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> MailboxTakeNextSoftOutcome {
    mailbox_take_soft_intervention(
        shared,
        provider,
        channel_id,
        None,
        TakeHeadCondition::Unchecked,
    )
    .await
}

pub(super) async fn mailbox_take_next_automatic_intervention(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> MailboxTakeNextSoftOutcome {
    // Recover a known replaced root before dequeue; prior-process inflight stays with its owner.
    #[cfg(unix)]
    {
        use super::herdr_terminate::root_replaced::preclaim;
        use super::recovery_engine::herdr_row_end::owner;
        let exact_live = match preclaim::before_idle(shared, provider, channel_id).await {
            Ok(exact_live) => exact_live,
            Err(_) => return MailboxTakeNextSoftOutcome::default(),
        };
        if (!exact_live
            || owner::restarted_herdr_hold(
                provider,
                channel_id.get(),
                shared.restart.current_generation,
            )
            .is_some())
            && owner::hold_queue(shared, provider, channel_id).await
        {
            return MailboxTakeNextSoftOutcome::default();
        }
    }
    // A turn-mode direct turn holds no token; a busy or unreadable transcript keeps the queue whole.
    if crate::services::tui_o::turn_mode::transcript_turns(channel_id.get()) {
        use super::turn_presence::activity::{Activity, activity_now};
        use crate::services::codex_tui::canary::{CANARY_CHANNEL, CANARY_TMUX};
        let observed = activity_now(shared, provider, channel_id).await;
        let cleared_canary_launch = observed.activity == Activity::Unknown
            && observed.reason == "session_identity_unresolved"
            && matches!(provider, ProviderKind::Codex)
            && channel_id.get() == CANARY_CHANNEL
            && crate::config::session_hosts::herdr_endpoint(channel_id.get()).is_none()
            && crate::services::tui_prompt_dedupe::clear_relaunch::relaunch_open(CANARY_TMUX);
        if observed.activity != Activity::Idle && !cleared_canary_launch {
            tracing::info!(
                provider = provider.as_str(),
                channel_id = channel_id.get(),
                activity = ?observed.activity,
                reason = observed.reason,
                "[turn_presence] dequeue_held"
            );
            let reason = "turn presence hold";
            super::arm_slow_idle_queue_backstop_if_queue_nonempty(
                shared, provider, channel_id, reason,
            )
            .await;
            return MailboxTakeNextSoftOutcome::default();
        }
    }
    let mut excluded_stale_primary_message_ids = std::collections::HashSet::new();
    let mut previous_observed_head = None;
    loop {
        let mut snapshot = super::mailbox_snapshot(shared, channel_id).await;
        let observed_head = snapshot.intervention_queue.first().map(QueueIdentity::of);
        if previous_observed_head.as_ref() != Some(&observed_head) {
            excluded_stale_primary_message_ids.clear();
        }
        previous_observed_head = Some(observed_head.clone());
        let condition = TakeHeadCondition::Observed(observed_head);
        snapshot.intervention_queue.retain(|intervention| {
            !excluded_stale_primary_message_ids.contains(&intervention.message_id)
        });
        let (selected_message_id, result) =
            match automatic_progression(shared, provider, channel_id, &snapshot) {
                AutomaticQueueProgression::Eligible(message_id) => {
                    #[cfg(any(test, feature = "test-support"))]
                    kickoff::before_take(channel_id).await;
                    (
                        Some(message_id),
                        mailbox_take_soft_intervention(
                            shared,
                            provider,
                            channel_id,
                            Some(message_id),
                            condition,
                        )
                        .await,
                    )
                }
                AutomaticQueueProgression::Empty => (
                    None,
                    mailbox_take_soft_intervention(shared, provider, channel_id, None, condition)
                        .await,
                ),
                AutomaticQueueProgression::BlockedByCappedRetries
                | AutomaticQueueProgression::BlockedByUnreadableRetryState => {
                    tracing::info!(
                        provider = provider.as_str(),
                        channel_id = channel_id.get(),
                        "AUTOMATIC-QUEUE-GUARD: preserving capped or unreadable busy-retry entries"
                    );
                    return MailboxTakeNextSoftOutcome::default();
                }
            };
        if result.selection_stale {
            super::arm_slow_idle_queue_backstop_if_queue_nonempty(
                shared,
                provider,
                channel_id,
                "automatic queue selection stale",
            )
            .await;
            return result;
        }
        let Some(intervention) = result.intervention.as_ref() else {
            if result.persistence_error.is_none()
                && result.has_more
                && let Some(message_id) = selected_message_id
            {
                excluded_stale_primary_message_ids.insert(message_id);
                continue;
            }
            return result;
        };
        if !intervention_became_capped(provider, channel_id, intervention) {
            return result;
        }

        let dispatch_lease = result
            .dispatch_lease
            .as_ref()
            .expect("dequeued automatic intervention must carry its dispatch lease")
            .clone();
        let restored = mailbox_restore_dequeued_head(
            shared,
            provider,
            channel_id,
            intervention.clone(),
            dispatch_lease,
        )
        .await;
        if !restored.enqueued {
            tracing::error!(
                provider = provider.as_str(),
                channel_id = channel_id.get(),
                message_id = intervention.message_id.get(),
                "AUTOMATIC-QUEUE-GUARD: capped-after-selection intervention restore failed"
            );
            return MailboxTakeNextSoftOutcome::default();
        }
    }
}

async fn mailbox_take_soft_intervention(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    primary_message_id: Option<MessageId>,
    head_condition: TakeHeadCondition,
) -> MailboxTakeNextSoftOutcome {
    loop {
        // A closed actor's refusal spends no catch-up retry.
        let Ok(result) = shared
            .mailbox(channel_id)
            .take_soft_matching_or_refused(
                super::queue_persistence_context(shared, provider, channel_id),
                primary_message_id,
                head_condition.clone(),
            )
            .await
        else {
            return MailboxTakeNextSoftOutcome::default();
        };
        if result.selection_stale {
            return MailboxTakeNextSoftOutcome {
                selection_stale: true,
                has_more: result.has_more,
                ..Default::default()
            };
        }
        let queue_len_after = result.queue_len_after;
        super::apply_queue_exit_feedback(shared, channel_id, &result.queue_exit_events).await;
        if let Some(error) = result.persistence_error {
            tracing::error!(
                provider = provider.as_str(),
                channel_id = channel_id.get(),
                error = %error,
                "mailbox dequeue failed durable pending-queue persistence"
            );
            return MailboxTakeNextSoftOutcome {
                selection_stale: false,
                intervention: None,
                dispatch_lease: None,
                has_more: result.has_more,
                persistence_error: Some(error),
            };
        }
        super::maybe_schedule_catch_up_retry_after_queue_drain(
            shared,
            provider,
            channel_id,
            queue_len_after,
        );
        let Some(intervention) = result.intervention else {
            return MailboxTakeNextSoftOutcome {
                selection_stale: false,
                intervention: None,
                dispatch_lease: None,
                has_more: result.has_more,
                persistence_error: None,
            };
        };

        if let Some(stale) = super::stale_dispatch_turn_for_queued_intervention(
            shared.pg_pool.as_ref(),
            &intervention,
        )
        .await
        {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ⏭ DISPATCH-GUARD: dropped queued terminal dispatch {} in channel {} (status={})",
                stale.dispatch_id,
                channel_id,
                stale.status
            );
            let queue_exit_events = [QueueExitEvent {
                intervention: intervention.clone(),
                kind: stale.queue_exit_kind,
            }];
            super::apply_queue_exit_feedback(shared, channel_id, &queue_exit_events).await;
            let _ = super::mailbox_abandon_pending_dispatch(
                shared,
                provider,
                channel_id,
                intervention.message_id,
            )
            .await;
            drop(result.dispatch_lease);
            if primary_message_id.is_some() {
                return MailboxTakeNextSoftOutcome {
                    selection_stale: false,
                    intervention: None,
                    dispatch_lease: None,
                    has_more: result.has_more,
                    persistence_error: None,
                };
            }
            continue;
        }

        return MailboxTakeNextSoftOutcome {
            selection_stale: false,
            intervention: Some(intervention),
            dispatch_lease: result.dispatch_lease,
            has_more: result.has_more,
            persistence_error: None,
        };
    }
}

pub(super) async fn mailbox_requeue_intervention_front(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    intervention: Intervention,
) -> MailboxEnqueueOutcome {
    let persistence = super::queue_persistence_context(shared, provider, channel_id);
    mailbox_front_requeue_outcome(shared, provider, channel_id, |h| {
        let (i, p) = (intervention.clone(), persistence.clone());
        async move { h.requeue_front(i, p).await }
    })
    .await
}

pub(super) async fn mailbox_restore_dequeued_head(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    intervention: Intervention,
    dispatch_lease: DispatchLeaseHandle,
) -> MailboxEnqueueOutcome {
    let persistence = super::queue_persistence_context(shared, provider, channel_id);
    mailbox_front_requeue_outcome(shared, provider, channel_id, |h| {
        let (i, p, lease) = (
            intervention.clone(),
            persistence.clone(),
            dispatch_lease.clone(),
        );
        async move { h.restore_dequeued_head(i, p, lease).await }
    })
    .await
}

/// Restitution: a purge-closed actor's `MailboxClosed` is replayed
/// on the fresh actor (whose lease check then sees a plain front requeue).
async fn mailbox_front_requeue_outcome<Fut>(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    request: impl FnMut(ChannelMailboxHandle) -> Fut,
) -> MailboxEnqueueOutcome
where
    Fut:
        std::future::Future<Output = crate::services::turn_orchestrator::RequeueInterventionResult>,
{
    let resolve = || Some(shared.mailbox(channel_id));
    let Some((_, result)) = retry_while_closed(channel_id, resolve, request).await else {
        return MailboxEnqueueOutcome::default();
    };
    super::apply_queue_exit_feedback(shared, channel_id, &result.queue_exit_events).await;
    if let Some(error) = result.persistence_error.as_ref() {
        tracing::warn!(
            provider = provider.as_str(),
            channel_id = channel_id.get(),
            error = %error,
            "mailbox requeue-front failed durable pending-queue persistence; pending dispatch marker remains the durable backstop"
        );
    }
    MailboxEnqueueOutcome {
        enqueued: result.enqueued && result.persistence_error.is_none(),
        merged: false,
        refusal_reason: result.refusal_reason,
        persistence_error: result.persistence_error,
        owner_pending: false,
    }
}

pub(super) async fn mailbox_abandon_unclaimed_dispatch_after_success(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    user_message_id: MessageId,
    dispatch_lease: DispatchLeaseHandle,
) {
    shared
        .mailbox(channel_id)
        .abandon_pending_dispatch_if_lease_matches(
            user_message_id,
            dispatch_lease,
            super::queue_persistence_context(shared, provider, channel_id),
        )
        .await;
}
