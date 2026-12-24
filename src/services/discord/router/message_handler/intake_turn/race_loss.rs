use super::*;
use crate::services::discord::gateway::send_intake_placeholder;

pub(in crate::services::discord::router::message_handler) mod mailbox_reaction;
mod queued_intake_cause;

pub(in crate::services::discord::router::message_handler) use queued_intake_cause::QueuedIntakeCause;

fn race_loss_persistence_failure(
    channel_id: ChannelId,
    persistence_error: Option<&str>,
) -> Result<(), Error> {
    let Some(persistence_error) = persistence_error else {
        return Ok(());
    };
    Err(std::io::Error::other(format!(
        "failed to persist queued intake for channel {}: {persistence_error}",
        channel_id.get()
    ))
    .into())
}

fn input_refusal(reason: Option<crate::services::turn_orchestrator::EnqueueRefusalReason>) -> bool {
    use crate::services::turn_orchestrator::EnqueueRefusalReason as R;
    matches!(reason, Some(R::ActorUnreachable))
}

fn race_loss_input_failure(
    channel: ChannelId,
    reason: Option<crate::services::turn_orchestrator::EnqueueRefusalReason>,
) -> Result<(), Error> {
    if !input_refusal(reason) {
        return Ok(());
    }
    Err(std::io::Error::other(format!(
        "queued intake refused for channel {}: {}",
        channel.get(),
        reason.unwrap().as_str()
    ))
    .into())
}

async fn enqueue_race_loss_requeued_intervention(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    user_msg_id: MessageId,
    intervention: Intervention,
    cause: QueuedIntakeCause,
) -> crate::services::discord::MailboxEnqueueOutcome {
    let outcome = crate::services::discord::queue_io::with_post_enqueue_idle_queue_kick_suppressed(
        crate::services::discord::mailbox_enqueue_intervention(
            shared,
            provider,
            channel_id,
            intervention,
        ),
    )
    .await;
    if input_refusal(outcome.refusal_reason) {
        return outcome;
    }
    if !outcome.enqueued && outcome.persistence_error.is_none() {
        return outcome;
    }
    if outcome.persistence_error.is_some() {
        let cleared = crate::services::discord::mailbox_clear_pending_dispatch_reservation(
            shared,
            provider,
            channel_id,
            user_msg_id,
        )
        .await;
        if !cleared {
            tracing::error!(
                provider = provider.as_str(),
                channel_id = channel_id.get(),
                user_message_id = user_msg_id.get(),
                "race-loss persistence rollback could not clear the pending dispatch reservation"
            );
        }
    } else {
        let abandoned = crate::services::discord::mailbox_abandon_pending_dispatch(
            shared,
            provider,
            channel_id,
            user_msg_id,
        )
        .await;
        if !abandoned {
            tracing::debug!(
                provider = provider.as_str(),
                channel_id = channel_id.get(),
                user_message_id = user_msg_id.get(),
                "race-loss enqueue had no matching pending dispatch reservation to abandon"
            );
        }
    }
    if outcome.enqueued && outcome.persistence_error.is_none() {
        use crate::services::discord::queue_io;
        match cause {
            QueuedIntakeCause::RaceLoss => {
                queue_io::schedule_race_loss_requeue_post_enqueue_idle_recheck(
                    shared.clone(),
                    provider.clone(),
                    channel_id,
                )
            }
            QueuedIntakeCause::SessionTransitionBusy => queue_io::kick_after_transition(
                shared,
                provider,
                channel_id,
                channel_id,
                "intake_session_transition_busy",
            ),
            QueuedIntakeCause::ExpiryDeferred => {
                queue_io::arm_slow_idle_queue_backstop_if_queue_nonempty(
                    shared,
                    provider,
                    channel_id,
                    "intake_expiry_deferred",
                )
                .await;
            }
        }
    }
    outcome
}
/// Runs the start-turn race-loss enqueue path (#3837): mailbox enqueue,
/// and queue-pending reaction lifecycle for a message that lost the mailbox
/// start-turn claim.
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_race_loss_enqueue(
    http: &Arc<serenity::http::Http>,
    shared: &Arc<SharedData>,
    token: &str,
    provider: &ProviderKind,
    channel_id: ChannelId,
    original_channel_id: ChannelId,
    turn_kind: TurnKind,
    request_owner: UserId,
    user_msg_id: MessageId,
    user_text: &str,
    reply_context: &Option<String>,
    has_reply_boundary: bool,
    merge_consecutive: bool,
    pending_uploads: &[crate::services::cluster::attachment_transfer::uploads::Upload],
    reply_to_user_message: bool,
    preserve_on_cancel: bool,
    verified_human_origin: bool,
    cause: QueuedIntakeCause,
    route: crate::services::turn_orchestrator::QueuedRoute,
) -> Result<(), Error> {
    let bot_owner_provider = crate::services::discord::resolve_discord_bot_provider(token);

    // Enqueue the intervention BEFORE any Discord HTTP await (#1332): once
    // the mailbox reports no pending entry for this channel, turn_bridge
    // clears the dispatch-role override, so a late enqueue would run the
    // queued turn under the default provider/role instead of the routing
    // the request expects.
    let enqueue_outcome = enqueue_race_loss_requeued_intervention(
        shared,
        &bot_owner_provider,
        channel_id,
        user_msg_id,
        build_race_requeued_intervention(
            request_owner,
            user_msg_id,
            user_text,
            preserve_on_cancel,
            reply_context.clone(),
            has_reply_boundary,
            merge_consecutive,
            pending_uploads.to_vec(),
        )
        .with_verified_human_origin(verified_human_origin)
        .with_route(route),
        cause,
    )
    .await;

    // #4078: a blind post-enqueue kick here would self-feed a
    // KICKOFF -> race-loss -> requeue loop while the race winner still holds
    // the token; the helper above suppresses it and kicks only if the
    // channel is already idle by the time the enqueue lands.

    // Every refusal, the failed save and unreachable mailbox included, is judged before the
    // branches below; the notice replies where the user wrote, not in a routed dispatch thread.
    let ids = (original_channel_id, user_msg_id);
    crate::services::discord::router::enqueue_loss::notify_if_lost(
        http,
        shared,
        ids,
        &enqueue_outcome,
        "race_loss",
    )
    .await;

    if let Some(persistence_error) = enqueue_outcome.persistence_error.as_ref() {
        tracing::error!(
            provider = provider.as_str(),
            channel_id = channel_id.get(),
            user_message_id = user_msg_id.get(),
            error = %persistence_error,
            "race-lost intake could not be persisted; returning failure to the caller"
        );
        return race_loss_persistence_failure(channel_id, Some(persistence_error));
    }

    if input_refusal(enqueue_outcome.refusal_reason) {
        return race_loss_input_failure(channel_id, enqueue_outcome.refusal_reason);
    }

    if !enqueue_outcome.enqueued {
        let ts = chrono::Local::now().format("%H:%M:%S");
        // #2728: log which refusal branch fired so race-loss dedup
        // incidents can be classified without re-reading code.
        tracing::info!(
            "  [{ts}] 🔁 RACE: race-lost intervention refused by mailbox before placeholder POST (channel {}, refusal_reason={}); no duplicate queue entry retained",
            channel_id,
            enqueue_outcome
                .refusal_reason
                .map(|r| r.as_str())
                .unwrap_or("unknown"),
        );
        return Ok(());
    }

    let background_placeholder = if turn_kind.is_background_trigger() {
        let reference = reply_to_user_message.then_some((channel_id, user_msg_id));
        match send_intake_placeholder(http.clone(), shared.clone(), channel_id, reference).await {
            Ok(message_id) => Some(message_id),
            Err(error) => {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::warn!(
                    "  [{ts}] ⚠ RACE: placeholder POST failed for race-lost message AFTER enqueue (channel {}, error={}); message remains queued, dispatch will POST fresh card",
                    channel_id,
                    error
                );
                crate::services::observability::emit_intake_placeholder_post_failed(
                    provider.as_str(),
                    channel_id.get(),
                    Some(user_msg_id.get()),
                    "race_after_enqueue",
                    "fresh_card_via_dispatch",
                    &error.to_string(),
                );
                return Ok(());
            }
        }
    } else {
        None
    };

    // #1116/#2036: enqueue already happened above, then the marker path
    // rechecks ownership after the Discord await so a fast dequeue cannot
    // leave a stale 📬 behind.
    let routed_to_thread = channel_id != original_channel_id;
    if !routed_to_thread {
        let emoji = crate::services::discord::queue_reactions::QUEUE_STANDALONE_PENDING_REACTION;
        mailbox_reaction::note_queue_pending(
            shared,
            http,
            channel_id,
            user_msg_id,
            enqueue_outcome.merged,
            None,
            "race_loss_message_queued",
        )
        .await;
        if !crate::services::discord::router::intake_gate::original_still_queued(
            shared,
            channel_id,
            user_msg_id,
        )
        .await
        {
            crate::services::discord::queue_marker::note_removed_current(
                shared,
                http,
                channel_id,
                user_msg_id,
                emoji,
                "race_loss_queue_self_heal",
            )
            .await;
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] 🔁 RACE: queue-pending {emoji} reacted after dequeue promotion (channel {}, msg {}); removed stale reaction",
                channel_id,
                user_msg_id
            );
        }
    }
    if let Some(message_id) = background_placeholder {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] 🔔 RACE: background-trigger placeholder preserved (channel {}, msg {})",
            channel_id,
            message_id
        );
    }
    let ts = chrono::Local::now().format("%H:%M:%S");
    // #5170: only the mailbox start-turn claim can be lost to "another turn".
    // A transition-busy requeue has no winning opponent to name, and saying so
    // sent operators looking for a competing turn that was never there.
    match cause {
        QueuedIntakeCause::RaceLoss => tracing::info!(
            "  [{ts}] 🔀 RACE: message queued (another turn won), channel {}",
            channel_id
        ),
        QueuedIntakeCause::ExpiryDeferred => {
            tracing::info!(%channel_id, "queued until session expiry resolves")
        }
        QueuedIntakeCause::SessionTransitionBusy => tracing::info!(
            "  [{ts}] 🔀 QUEUE: message queued (session transition held at intake), channel {}",
            channel_id
        ),
    }
    return Ok(());
}

#[cfg(test)]
#[path = "race_loss/requeue_tests.rs"]
mod race_loss_requeue_tests;

#[cfg(test)]
mod mailbox_reaction_tests;
