use std::sync::Arc;

use poise::serenity_prelude as serenity;

use crate::services::discord::{MailboxEnqueueOutcome, SharedData};
use crate::services::turn_orchestrator::EnqueueRefusalReason;

const LOST_NOTICE: &str = "⚠️ 이 메시지는 큐에 넣지 못해 아직 실행하지 않았어요. 서버가 놓친 글을 다시 확인하니, 몇 분 뒤에도 시작되지 않을 때만 다시 보내 주세요.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::services::discord::router) enum EnqueueVerdict {
    Retained,
    Pending,
    Lost,
}

fn verdict(outcome: &MailboxEnqueueOutcome) -> EnqueueVerdict {
    use EnqueueRefusalReason as R;
    if outcome.owner_pending {
        return EnqueueVerdict::Pending;
    }
    if outcome.persistence_error.is_some() {
        return EnqueueVerdict::Lost;
    }
    let absorbed = matches!(
        outcome.refusal_reason,
        Some(
            R::AlreadyActiveTurn
                | R::AbsorbedByActiveTurn
                | R::ClaimedSinceObservation
                | R::SourceIdAlreadyQueued
                | R::SourceIdPendingOrActive
                | R::LastItemDedup
        )
    );
    if outcome.enqueued || absorbed {
        EnqueueVerdict::Retained
    } else {
        EnqueueVerdict::Lost
    }
}

pub(in crate::services::discord::router) async fn notify_if_lost(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    (channel_id, message_id): (serenity::ChannelId, serenity::MessageId),
    outcome: &MailboxEnqueueOutcome,
    site: &'static str,
) -> EnqueueVerdict {
    let verdict = verdict(outcome);
    if verdict != EnqueueVerdict::Lost {
        if !outcome.enqueued {
            tracing::debug!(
                channel_id = channel_id.get(),
                message_id = message_id.get(),
                site,
                refusal_reason = outcome.refusal_reason.map(EnqueueRefusalReason::as_str),
                ?verdict,
                "intake enqueue refusal kept the input"
            );
        }
        return verdict;
    }
    tracing::warn!(
        channel_id = channel_id.get(),
        message_id = message_id.get(),
        site,
        refusal_reason = outcome.refusal_reason.map(EnqueueRefusalReason::as_str),
        persistence_error = outcome.persistence_error.as_deref(),
        "intake enqueue refused; input lost, asking for a resend"
    );
    let sent =
        crate::services::discord::outbound::serenity_reference::send_referenced_lifecycle_notice(
            http.clone(),
            shared.clone(),
            channel_id,
            message_id,
            LOST_NOTICE,
            format!("enqueue-lost:{}", message_id.get()),
            "enqueue_lost".into(),
        )
        .await;
    if let Err(error) = sent {
        tracing::warn!(%error, site, "failed to send the lost-input notice");
    }
    verdict
}
