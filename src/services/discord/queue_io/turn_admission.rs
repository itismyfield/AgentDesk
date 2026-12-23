//! One mailbox/token admission boundary shared by chat, headless and routine turns.
use super::*;
#[cfg(any(test, feature = "test-support"))]
use crate::services::turn_orchestrator::RecoveryKickoffResult;
use crate::services::turn_orchestrator::{
    ClaimObservation, TryStartTurnResult, TurnAdmissionOrder,
};

pub async fn mailbox_try_start_turn_kinded_with_feedback(
    shared: &SharedData,
    channel_id: ChannelId,
    cancel_token: Arc<CancelToken>,
    request_owner: UserId,
    user_message_id: MessageId,
    turn_kind: ActiveTurnKind,
) -> bool {
    mailbox_try_start_turn_ordered(
        shared,
        channel_id,
        cancel_token,
        request_owner,
        user_message_id,
        AdmissionClaim::Kinded(turn_kind, TurnAdmissionOrder::Immediate),
    )
    .await
    .started
}

/// #5937 — the Discord text-intake claim. Unlike recovery, reaper and healing
/// claims, this one is inbound traffic, so it waits behind anything already
/// queued for the channel instead of taking an idle slot ahead of it.
pub async fn mailbox_try_start_turn_behind_queue(
    shared: &SharedData,
    channel_id: ChannelId,
    cancel_token: Arc<CancelToken>,
    request_owner: UserId,
    user_message_id: MessageId,
    front: Option<crate::services::turn_orchestrator::OwnerFront>,
) -> bool {
    let claim = match front {
        Some(front) => AdmissionClaim::Owner(front),
        None => {
            AdmissionClaim::Kinded(ActiveTurnKind::UserOrAgent, TurnAdmissionOrder::BehindQueue)
        }
    };
    mailbox_try_start_turn_ordered(
        shared,
        channel_id,
        cancel_token,
        request_owner,
        user_message_id,
        claim,
    )
    .await
    .started
}

/// Recovery re-mint of a persisted episode: refused by the mailbox actor, in
/// the same step as the claim, when that episode did not start after the last
/// exact release.
pub async fn mailbox_try_start_turn_unless_released(
    shared: &SharedData,
    channel_id: ChannelId,
    cancel_token: Arc<CancelToken>,
    request_owner: UserId,
    user_message_id: MessageId,
) -> TryStartTurnResult {
    let episode_nonce = cancel_token.turn_nonce().map(str::to_owned);
    mailbox_try_start_turn_adopting(
        shared,
        channel_id,
        cancel_token,
        request_owner,
        user_message_id,
        ActiveTurnKind::UserOrAgent,
        episode_nonce,
    )
    .await
}

/// Row -> lease re-adoption: the claim's own step refuses the ROW's episode unless it
/// started after the last exact release, and records the installed token as started.
pub async fn mailbox_try_start_turn_adopting(
    shared: &SharedData,
    channel_id: ChannelId,
    cancel_token: Arc<CancelToken>,
    request_owner: UserId,
    user_message_id: MessageId,
    kind: ActiveTurnKind,
    episode_nonce: Option<String>,
) -> TryStartTurnResult {
    mailbox_try_start_turn_ordered(
        shared,
        channel_id,
        cancel_token,
        request_owner,
        user_message_id,
        AdmissionClaim::Adopt(kind, episode_nonce),
    )
    .await
}

/// The mailbox claim an admitted turn issues.
#[derive(Clone)]
enum AdmissionClaim {
    Kinded(ActiveTurnKind, TurnAdmissionOrder),
    /// An immediate claim the actor's recovery fence may refuse for the named episode.
    Adopt(ActiveTurnKind, Option<String>),
    /// The owner's claimed front, which only that exact front passes.
    Owner(crate::services::turn_orchestrator::OwnerFront),
}

async fn mailbox_try_start_turn_ordered(
    shared: &SharedData,
    channel_id: ChannelId,
    cancel_token: Arc<CancelToken>,
    request_owner: UserId,
    user_message_id: MessageId,
    claim: AdmissionClaim,
) -> TryStartTurnResult {
    let _recovery_admission = match crate::services::agent_recovery::admission::admit(
        &channel_id.get().to_string(),
        &shared.provider,
    )
    .await
    {
        Ok(guard) => guard,
        Err(error) => {
            tracing::warn!(
                channel_id = channel_id.get(),
                provider = shared.provider.as_str(),
                error,
                "recovery mailbox admission refused"
            );
            return TryStartTurnResult::default();
        }
    };
    let persistence = queue_persistence_context(shared, &shared.provider, channel_id);
    let turn_nonce = cancel_token.turn_nonce().map(str::to_owned);
    let logged = match &claim {
        AdmissionClaim::Kinded(kind, order) => format!("Kinded({kind:?}, {order:?})"),
        AdmissionClaim::Adopt(kind, episode) => format!("Adopt({kind:?}, {episode:?})"),
        AdmissionClaim::Owner(_) => "Owner".to_string(),
    };
    let result = shared
        .mailboxes
        .with_current_mailbox(channel_id, |mailbox| async move {
            match claim {
                AdmissionClaim::Owner(front) => {
                    let claimant = (cancel_token, request_owner);
                    mailbox
                        .try_start_owner_front(claimant, front, persistence)
                        .await
                }
                AdmissionClaim::Kinded(turn_kind, admission_order) => {
                    mailbox
                        .try_start_turn_kinded_with_persistence(
                            cancel_token,
                            request_owner,
                            user_message_id,
                            turn_kind,
                            admission_order,
                            persistence,
                        )
                        .await
                }
                AdmissionClaim::Adopt(kind, episode_nonce) => {
                    mailbox
                        .try_start_turn_adopting(
                            cancel_token,
                            request_owner,
                            user_message_id,
                            kind,
                            episode_nonce,
                            persistence,
                        )
                        .await
                }
            }
        })
        .await;
    if result.started
        && let Err(error) = crate::services::discord::inject_disposition::dispatched::record(
            &shared.provider,
            channel_id,
            user_message_id,
            &result.absorbed_source_ids,
        )
    {
        tracing::warn!(channel_id = channel_id.get(), %error, "dispatch evidence not preserved; catch-up may rescan input");
    }
    // The alias lands before the claim is reported, hence before any delivery
    // of this episode can append `(user_message_id, turn_nonce)`.
    if result.started
        && !result.absorbed_source_ids.is_empty()
        && let Some(turn_nonce) = turn_nonce.as_deref()
    {
        let absorbed: Vec<u64> = result
            .absorbed_source_ids
            .iter()
            .map(|id| id.get())
            .collect();
        crate::services::discord::outbound::completed_turn_ledger::record_merged_alias(
            &shared.provider,
            channel_id.get(),
            user_message_id.get(),
            turn_nonce,
            &absorbed,
        );
    }
    apply_queue_exit_feedback(shared, channel_id, &result.queue_exit_events).await;
    if let Some(error) = result.persistence_error.as_ref() {
        tracing::error!(
            provider = shared.provider.as_str(),
            channel_id = channel_id.get(),
            user_message_id = user_message_id.get(),
            claim = %logged,
            error = %error,
            "mailbox try-start failed durable active-source queue purge"
        );
    }
    result
}

#[cfg(any(test, feature = "test-support"))]
pub async fn mailbox_recovery_kickoff(
    shared: &SharedData,
    channel_id: ChannelId,
    cancel_token: Arc<CancelToken>,
    request_owner: UserId,
    user_message_id: Option<MessageId>,
) -> RecoveryKickoffResult {
    let Ok(_admission) = crate::services::agent_recovery::admission::admit(
        &channel_id.get().to_string(),
        &shared.provider,
    )
    .await
    else {
        return RecoveryKickoffResult::Unavailable;
    };
    let result = shared
        .mailboxes
        .with_current_mailbox(channel_id, |mailbox| async move {
            mailbox
                .recovery_kickoff(cancel_token, request_owner, user_message_id)
                .await
        })
        .await;
    if result.activated_turn() {
        crate::services::discord::bot_runtime::increment_global_active(shared, "recovery_kickoff");
    } else {
        // Only `Activated` gives the caller a slot to drive; the occupant keeps
        // its lease and the recovered inflight row is not adopted.
        tracing::warn!(
            channel_id = channel_id.get(),
            outcome = ?result,
            "recovery kickoff did not claim the mailbox slot"
        );
    }
    result
}

#[cfg(test)]
#[path = "turn_admission_tests.rs"]
mod tests;

/// Replies to each source whose input could not be stored, asking the author to resend it.
pub async fn input_persistence_refusal_notice(
    shared: &SharedData,
    channel: ChannelId,
    sources: &[u64],
) {
    let Some(http) = shared.serenity_http_or_token_fallback() else {
        return;
    };
    let text = "입력을 저장하지 못했습니다. 원본을 유지하고 다시 시도해 주세요.";
    for source in sources {
        if super::super::http::send_channel_message_with_reference(
            &http,
            channel,
            text,
            channel,
            MessageId::new(*source),
        )
        .await
        .is_err()
        {
            tracing::warn!(
                channel_id = channel.get(),
                source,
                "input refusal notice failed; responsibility retained"
            );
        }
    }
}

/// `observed` is the claim observation of the snapshot that
/// classified `intervention` (catch-up); `None` for live intake.
pub async fn mailbox_enqueue_observed_intervention(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    intervention: Intervention,
    observed: Option<ClaimObservation>,
) -> MailboxEnqueueOutcome {
    enqueue_intervention(shared, provider, channel_id, intervention, observed, None).await
}

pub async fn mailbox_enqueue_live_intervention(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    intervention: Intervention,
    custody: Option<EnqueueCustody>,
) -> MailboxEnqueueOutcome {
    let message_id = intervention.message_id.get();
    let outcome =
        enqueue_intervention(shared, provider, channel_id, intervention, None, custody).await;
    if outcome.enqueued && outcome.persistence_error.is_none() {
        crate::logging::intake_stage::mark(message_id, "queued", None);
    }
    outcome
}

async fn enqueue_intervention(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    intervention: Intervention,
    observed: Option<ClaimObservation>,
    mut custody: Option<EnqueueCustody>,
) -> MailboxEnqueueOutcome {
    let history = observed.is_some() && shared.channel_restart_recovery_pending(channel_id);
    if let Some(outcome) = super::input_owner::ingress::enqueue_ordered(
        shared,
        provider,
        channel_id,
        &intervention,
        history,
        &mut custody,
    )
    .await
    {
        if let Some(tx) = custody {
            tx.release().await;
        }
        return outcome;
    }
    let persistence = queue_persistence_context(shared, provider, channel_id);
    let result = shared
        .mailboxes
        .with_current_mailbox(channel_id, |mailbox| {
            commit_in_custody(custody, async move {
                mailbox
                    .enqueue_ordered(intervention, persistence, observed, history)
                    .await
            })
        })
        .await;
    let Ok(result) = result else {
        return MailboxEnqueueOutcome {
            enqueued: false,
            merged: false,
            refusal_reason: None,
            persistence_error: Some("writer custody enqueue unconfirmed".into()),
            owner_pending: true,
        };
    };
    apply_queue_exit_feedback(shared, channel_id, &result.queue_exit_events).await;
    if let Some(error) = result.persistence_error.as_ref() {
        tracing::error!(
            provider = provider.as_str(),
            channel_id = channel_id.get(),
            error = %error,
            "mailbox enqueue failed durable pending-queue persistence"
        );
    }
    if result.enqueued && result.persistence_error.is_none() {
        schedule_post_enqueue_idle_queue_kick(shared.clone(), provider.clone(), channel_id);
    }
    MailboxEnqueueOutcome {
        enqueued: result.enqueued,
        merged: result.merged,
        refusal_reason: result.refusal_reason,
        persistence_error: result.persistence_error,
        owner_pending: false,
    }
}
