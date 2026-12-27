use std::sync::Arc;

use poise::serenity_prelude as serenity;

use super::super::{
    Data, Error, Intervention, advance_last_message_checkpoint, bot_runtime,
    mailbox_enqueue_intervention, queue_reactions, rate_limit_wait,
};
use super::intake_gate::queue_effects;
use crate::services::turn_orchestrator::EnqueueRefusalReason;

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum IntakeQueueCommitSource {
        ReconcileGate => "reconcile_gate",
        DrainMode => "drain_mode",
    }
    fn as_str(self) -> &'static str
);

pub(super) async fn commit_soft_intervention_transaction(
    http: &Arc<serenity::Http>,
    data: &Data,
    channel_id: serenity::ChannelId,
    original: Intervention,
    source: IntakeQueueCommitSource,
) -> Result<(), Error> {
    let shared = &data.shared;
    let shutting_down = source == IntakeQueueCommitSource::DrainMode
        && shared
            .restart
            .shutting_down
            .load(std::sync::atomic::Ordering::Relaxed);
    let message_id = original.message_id;
    let human = !original.author_is_bot;
    let save = crate::logging::intake_stage::Span::start(message_id.get(), "queue_commit");
    let outcome = mailbox_enqueue_intervention(shared, &data.provider, channel_id, original).await;
    let failed = outcome.persistence_error.is_some();
    let accepted = outcome.enqueued && !failed;
    if human && accepted {
        shared.note_live_history(channel_id);
    }
    let duplicate =
        !failed && outcome.refusal_reason == Some(EnqueueRefusalReason::SourceIdAlreadyQueued);
    let (status, stage) = if failed {
        ("failed", "storage_failed")
    } else if accepted && outcome.merged {
        ("enqueued", "merged")
    } else if accepted {
        ("enqueued", "enqueued")
    } else if duplicate {
        ("refused", "already_queued")
    } else {
        ("refused", "refused")
    };
    save.finish(stage);

    let mut steps = Vec::new();
    if outcome.enqueued {
        steps.push("mailbox_enqueued");
    }
    let emoji = match source {
        IntakeQueueCommitSource::ReconcileGate => queue_reactions::QUEUE_RECONCILE_PENDING_REACTION,
        IntakeQueueCommitSource::DrainMode => queue_reactions::QUEUE_STANDALONE_PENDING_REACTION,
    };
    let repair = if accepted || duplicate {
        queue_effects::repair_pending_reaction(shared, http, channel_id, message_id, emoji).await
    } else {
        None
    };
    let pending_reaction = match repair {
        Some(true) => {
            steps.push("pending_reaction_applied");
            format!("apply:{emoji}")
        }
        None if !failed => "skip:refused".to_string(),
        _ => "skip:failed".to_string(),
    };

    if accepted {
        advance_last_message_checkpoint(shared, &data.provider, channel_id, message_id);
        steps.push("checkpoint_advanced");
    }
    let committed_steps = if steps.is_empty() {
        "none".to_string()
    } else {
        steps.join(",")
    };
    let refusal_reason = if !failed && !accepted {
        outcome
            .refusal_reason
            .map(EnqueueRefusalReason::as_str)
            .unwrap_or("none")
    } else {
        "none"
    };
    let persistence_error = outcome.persistence_error.as_deref().unwrap_or("none");
    macro_rules! log_commit {
        ($level:ident, $message:literal) => {
            tracing::$level!(
                channel_id = channel_id.get(),
                message_id = message_id.get(),
                source = source.as_str(),
                outcome = status,
                committed_steps = committed_steps.as_str(),
                pending_reaction = pending_reaction.as_str(),
                refusal_reason,
                persistence_error,
                $message
            )
        };
    }
    if failed {
        log_commit!(
            warn,
            "discord intake queue transaction finished with failed commit"
        );
    } else {
        log_commit!(info, "discord intake queue transaction committed");
    }

    match source {
        IntakeQueueCommitSource::ReconcileGate if failed => {
            rate_limit_wait(shared, channel_id).await;
            let _ = crate::services::discord::http::send_channel_message(
                http,
                channel_id,
                "⚠️ 메시지 큐 저장 중 오류가 감지되어 접수 표시를 생략했어.",
            )
            .await;
            return Err(format!(
                "message queue save failed in channel {channel_id} for message {message_id}"
            )
            .into());
        }
        IntakeQueueCommitSource::ReconcileGate => {}
        IntakeQueueCommitSource::DrainMode if !accepted => {
            super::enqueue_loss::notify_if_lost(
                http,
                shared,
                (channel_id, message_id),
                &outcome,
                source.as_str(),
            )
            .await;
        }
        IntakeQueueCommitSource::DrainMode => {
            tracing::info!(
                channel_id = channel_id.get(),
                message_id = message_id.get(),
                shutting_down,
                global_stop = shared.restart.input_grants.stopped(),
                "restart drain retained queued input"
            );
            if shutting_down {
                bot_runtime::persist_last_message_checkpoints(shared, &data.provider);
            }
        }
    }
    Ok(())
}
