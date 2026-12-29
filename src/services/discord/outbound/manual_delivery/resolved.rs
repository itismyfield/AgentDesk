use super::super::send_gate::{ManualOutboundOptions, ManualSend};
use super::*;
use crate::services::discord::command_audit;

#[derive(Clone, Copy)]
pub(in crate::services::discord::outbound) struct ManualNotification<'a> {
    pub channel_id: &'a str,
    pub content: &'a str,
    pub bot: &'a str,
    pub source: &'a str,
    pub summary: Option<&'a str>,
    pub delivery_id: Option<ManualOutboundDeliveryId<'a>>,
    pub routine_nonce_enabled: bool,
}

pub(in crate::services::discord::outbound) struct ResolvedManualMessage<'a> {
    pub channel_id_raw: u64,
    pub target: &'a str,
    pub notification: ManualNotification<'a>,
    pub pg_pool: Option<&'a PgPool>,
    pub record_transcript: bool,
    pub transcript_source_label: Option<&'a str>,
}

pub(in crate::services::discord::outbound) async fn send_authorized_manual_message<
    C: DiscordOutboundClient,
>(
    client: &C,
    dedup: &OutboundDeduper,
    mut request: ResolvedManualMessage<'_>,
    options: &ManualOutboundOptions,
) -> ManualSend {
    request.notification.routine_nonce_enabled = routine_incident_nonce::enabled(
        options.trusted_internal_outbox,
        request.notification.source,
    );
    let command_actor = options.command_audit_actor.clone();
    let ResolvedManualMessage {
        channel_id_raw,
        target,
        notification,
        pg_pool,
        record_transcript,
        transcript_source_label,
    } = request;
    let ManualNotification {
        content,
        source,
        bot,
        ..
    } = notification;
    let channel_id = ChannelId::new(channel_id_raw);
    let command_intent = if let Some(actor) = command_actor {
        let Some(pool) = pg_pool else {
            return ManualSend::Answered(
                "503 Service Unavailable",
                serde_json::json!({"ok": false, "error": "Discord audit database unavailable"})
                    .to_string(),
            );
        };
        match command_audit::begin_post(pool, actor, channel_id_raw).await {
            Ok(intent) => Some(intent),
            Err(error) => {
                tracing::error!(channel_id = channel_id_raw, %error, "could not persist pre-post command audit intent");
                return ManualSend::Answered(
                    "503 Service Unavailable",
                    serde_json::json!({"ok": false, "error": "could not persist command audit intent"})
                        .to_string(),
                );
            }
        }
    } else {
        None
    };
    let send_result = deliver_manual_notification(client, dedup, notification).await;
    match send_result {
        ManualDeliveryOutcome::Sent {
            message_id,
            delivery,
        } => {
            if let Some(intent) = command_intent {
                intent.finish_post(&message_id, delivery).await;
            }
            let ts = chrono::Local::now().format("%H:%M:%S");
            let emoji = manual_delivery_log_emoji(bot);
            let delivery_tag = delivery
                .map(|value| format!(" +{value}"))
                .unwrap_or_default();
            tracing::info!(
                "  [{ts}] {emoji} ROUTE: [{source}] → channel {channel_id} (bot={bot}{delivery_tag})"
            );
            if record_transcript && !message_id.is_empty() && !content.trim().is_empty() {
                record_manual_message_transcript(
                    pg_pool,
                    channel_id_raw,
                    &message_id,
                    content,
                    transcript_source_label,
                )
                .await;
            }
            let mut response = serde_json::json!({
                "ok": true,
                "target": format!("channel:{channel_id}"),
                "channel_id": channel_id.get().to_string(),
                "message_id": message_id,
                "source": source,
                "bot": bot,
                "sent_at": chrono::Utc::now().to_rfc3339(),
            });
            if let Some(delivery) = delivery {
                response["delivery"] = serde_json::Value::String(delivery.to_string());
            }
            if target != format!("channel:{channel_id}") {
                response["requested_target"] = serde_json::Value::String(target.to_string());
            }
            ManualSend::Answered("200 OK", response.to_string())
        }
        ManualDeliveryOutcome::Failed { ref detail }
        | ManualDeliveryOutcome::Conflict { ref detail }
        | ManualDeliveryOutcome::Refused { ref detail } => {
            if let Some(intent) = command_intent {
                intent.discard().await;
            }
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!("  [{ts}] ⚠ ROUTE: failed to send to channel {channel_id}: {detail}");
            ManualSend::DiscordFailed(send_result.failure_status(), detail.clone())
        }
    }
}
