use serenity::model::id::{ChannelId, MessageId, UserId};

use super::super::shared_data::SharedData;
use super::super::turn_finalizer::execution_context::ExecutionContext;
use super::{MailboxEnqueueOutcome, mailbox_requeue_intervention_front};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_orchestrator::{
    EnqueueRefusalReason, Intervention, SourceMessageQueuedGeneration,
};

pub async fn requeue_inflight(
    shared: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    turn: &ExecutionContext,
    created_at: std::time::Instant,
) -> MailboxEnqueueOutcome {
    if turn.user_msg_id == 0 || turn.user_text.trim().is_empty() {
        return MailboxEnqueueOutcome::default();
    }
    let message_id = MessageId::new(turn.user_msg_id);
    let retry_message_id = MessageId::new(turn.busy_followup_retry_user_msg_id);
    let queued_generation = shared.restart.current_generation;
    // Every merged id rides along so catch-up never recovers one twice. Row order stays because
    // the text fallback maps lines to ids by position; a missing primary or retry goes last.
    let mut source_message_ids: Vec<MessageId> = turn
        .source_message_ids
        .iter()
        .filter(|id| **id != 0)
        .map(|id| MessageId::new(*id))
        .collect();
    source_message_ids.extend([message_id, retry_message_id]);
    let mut seen = std::collections::HashSet::new();
    source_message_ids.retain(|id| seen.insert(*id));
    let source_message_queued_generations = source_message_ids
        .iter()
        .map(|&source_id| {
            if source_id == message_id && turn.followup_preserve_on_cancel {
                let mut source =
                    SourceMessageQueuedGeneration::user_instruction(source_id, queued_generation);
                if let [origin] = turn.input_origin_ids.as_slice()
                    && turn.source_message_ids.len() <= 1
                {
                    source.origin_id = Some(origin.clone());
                    source.origin = Some("http_start".into());
                }
                source
            } else {
                SourceMessageQueuedGeneration::new(source_id, queued_generation)
            }
        })
        .collect();
    let intervention = Intervention {
        author_id: UserId::new(turn.request_owner_user_id),
        author_is_bot: false,
        message_id,
        queued_generation,
        source_message_ids,
        source_message_queued_generations,
        source_text_segments: Vec::new(),
        text: turn.user_text.clone(),
        mode: crate::services::turn_orchestrator::InterventionMode::Soft,
        created_at,
        reply_context: turn.followup_reply_context.clone(),
        has_reply_boundary: turn.followup_has_reply_boundary,
        merge_consecutive: turn.followup_merge_consecutive,
        pending_uploads: turn.followup_pending_uploads.clone(),
    };
    mailbox_requeue_intervention_front(shared, provider, channel_id, intervention).await
}

pub async fn defer_unstarted_turn(
    shared: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    turn: &ExecutionContext,
    cancel: &std::sync::Arc<CancelToken>,
    requeue: bool,
    reason: &'static str,
    release: super::super::queue_io::QueueReleaseWatch,
) -> bool {
    let channel = ChannelId::new(turn.channel_id);
    let requeue = requeue && !turn.silent_turn && turn.delivery_bot.is_none();
    let transition = if requeue {
        fence_handback(shared, channel).await
    } else {
        None
    };
    let finish =
        super::super::mailbox_finish::mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
            shared,
            provider,
            channel,
            MessageId::new(turn.user_msg_id),
            turn.turn_nonce.clone(),
            std::time::Instant::now(),
            Some(cancel.clone()),
        )
        .await;
    let released = finish.removed_token.is_some();
    if let Some(removed) = finish.removed_token {
        removed.mark_completion_cleanup();
        removed
            .cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);
        super::super::saturating_decrement_global_active(shared);
    }
    if !requeue {
        if released && finish.has_pending {
            super::super::schedule_deferred_idle_queue_kickoff_immediate(
                shared.clone(),
                provider.clone(),
                channel,
                reason,
            );
        }
        tracing::warn!(
            channel_id = turn.channel_id,
            provider = provider.as_str(),
            accepted = false,
            "{reason}"
        );
        return false;
    }
    let queued = Box::pin(requeue_inflight(
        shared,
        provider,
        channel,
        turn,
        cancel.input_created_at,
    ))
    .await;
    drop(transition);
    tracing::warn!(
        channel_id = turn.channel_id,
        provider = provider.as_str(),
        accepted = queued.enqueued,
        "{reason}"
    );
    let accepted = queued.persistence_error.is_none()
        && (queued.enqueued
            || queued.merged
            || matches!(
                queued.refusal_reason,
                Some(
                    EnqueueRefusalReason::SourceIdAlreadyQueued
                        | EnqueueRefusalReason::LastItemDedup
                )
            ));
    if accepted {
        release.arm(None, reason);
    }
    accepted
}

async fn fence_handback(
    shared: &SharedData,
    channel: ChannelId,
) -> Option<tokio::sync::OwnedMutexGuard<()>> {
    let guard = shared.session_transition_locks.acquire(channel).await.ok();
    if guard.is_none() {
        tracing::warn!(
            channel_id = channel.get(),
            "session transition stayed busy; claim handback runs unfenced"
        );
    }
    guard
}
