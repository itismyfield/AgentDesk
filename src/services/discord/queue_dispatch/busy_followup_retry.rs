use serenity::model::id::{ChannelId, MessageId, UserId};

use super::super::shared_data::SharedData;
use super::super::turn_finalizer::execution_context::ExecutionContext;
use super::{MailboxEnqueueOutcome, mailbox_requeue_intervention_front};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::{Intervention, SourceMessageQueuedGeneration};

/// Front-restores a claimed turn that never started; it predates queued interventions, and the
/// deferred kickoff prevents hot loops.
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
