//! Decides whether a refused intake enqueue lost the input, and sends the one notice that says so.
use std::sync::Arc;

use poise::serenity_prelude as serenity;

use crate::services::discord::{MailboxEnqueueOutcome, SharedData};
use crate::services::turn_orchestrator::EnqueueRefusalReason;

const LOST_NOTICE: &str =
    "⚠️ 이 메시지는 큐에 넣지 못해 처리되지 않을 수 있어요. 필요하면 다시 보내 주세요.";

/// A refusal keeps the input only when the same source is already queued, merged, active or
/// reserved; a failed save and every other reason leave it nowhere.
fn lost(outcome: &MailboxEnqueueOutcome) -> bool {
    use EnqueueRefusalReason as R;
    if outcome.refusal_reason.is_some() || outcome.persistence_error.is_some() {
        return false;
    }
    if !outcome.enqueued {
        return false;
    }
    if outcome.persistence_error.is_some() {
        return true;
    }
    !outcome.enqueued
        && !matches!(
            outcome.refusal_reason,
            Some(
                R::AlreadyActiveTurn
                    | R::AbsorbedByActiveTurn
                    | R::ClaimedSinceObservation
                    | R::SourceIdAlreadyQueued
                    | R::SourceIdPendingOrActive
                    | R::LastItemDedup
            )
        )
}

/// Warns and replies once to a lost input asking for a resend; an absorbed refusal stays silent.
pub(in crate::services::discord::router) async fn notify_if_lost(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    (channel_id, message_id): (serenity::ChannelId, serenity::MessageId),
    outcome: &MailboxEnqueueOutcome,
    site: &'static str,
) {
    if !lost(outcome) {
        return;
    }
    tracing::warn!(
        channel_id = channel_id.get(),
        message_id = message_id.get(),
        site,
        refusal_reason = outcome.refusal_reason.map(EnqueueRefusalReason::as_str),
        persistence_error = outcome.persistence_error.as_deref(),
        "intake enqueue refused; input lost, asking for a resend"
    );
    // The fixed correlation id lets the outbound deduper keep a second refusal of this input silent.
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
}
