use crate::domain::ids::ChannelId;
use sqlx::PgPool;

use super::super::PendingMessageOutboxRow;
use crate::services::chat::outbound::send_gate::{
    ManualDeliveryAttempt, ManualOutboundOptions, attempt_manual_delivery,
};
use crate::services::chat::status::HealthRegistry;

#[derive(serde::Deserialize)]
struct SessionNotice {
    version: u8,
    provider_hint: Option<String>,
    content: String,
}

pub(super) fn delivery_content(content: &str, source: &str, reason_code: Option<&str>) -> String {
    if crate::services::message_outbox::is_non_turn_operational_alert(source, reason_code) {
        crate::domain::outbound::alert_origin::prepend_operational_alert_origin(content)
    } else {
        content.to_string()
    }
}

pub(super) fn card_notice(row: &PendingMessageOutboxRow) -> bool {
    matches!(
        (row.source.as_str(), row.reason_code.as_deref()),
        ("queue_overflow_notice", Some("queue_overflow.evict"))
            | (
                "retained_input_notice",
                Some(
                    "refused.readiness_unproven"
                        | "retained.unconfirmed"
                        | "provider.exit"
                        | "pending.unproven"
                )
            )
            | (
                "lifecycle_notifier",
                Some(
                    "lifecycle.session_resume_failed"
                        | "session_rotation.kept"
                        | "effort.restart_interrupted"
                )
            )
            | ("tui_o_alarm", Some("tui_o.writer_alarm"))
            | (
                "system",
                Some(
                    "project_done"
                        | "project_engine"
                        | "remote_agent.timeout"
                        | "remote_agent.registration_failed"
                        | "remote_agent.delivery_unknown"
                )
            )
            | (
                "routine-runtime",
                Some("routine_run_attention" | "routine_paused")
            )
    )
}

fn unavailable(detail: impl Into<String>) -> ManualDeliveryAttempt {
    Err(("503 Service Unavailable", detail.into()))
}

pub(super) async fn deliver(
    registry: &HealthRegistry,
    pg_pool: &PgPool,
    row: &PendingMessageOutboxRow,
) -> Option<ManualDeliveryAttempt> {
    let raw = match sqlx::query_scalar::<_, Option<serde_json::Value>>(
        "SELECT session_notice FROM message_outbox WHERE id = $1",
    )
    .bind(row.id)
    .fetch_optional(pg_pool)
    .await
    {
        Ok(Some(None)) => return None,
        Ok(Some(Some(raw))) => raw,
        Ok(None) => return Some(unavailable("claimed session notice row disappeared")),
        Err(error) => return Some(unavailable(format!("load session notice: {error}"))),
    };
    Some(deliver_marked(registry, pg_pool, row, raw).await)
}

async fn deliver_marked(
    registry: &HealthRegistry,
    pg_pool: &PgPool,
    row: &PendingMessageOutboxRow,
    raw: serde_json::Value,
) -> ManualDeliveryAttempt {
    let notice = match serde_json::from_value::<SessionNotice>(raw) {
        Ok(notice) => notice,
        Err(error) => return unavailable(format!("invalid session notice: {error}")),
    };
    let card = card_notice(row);
    if notice.version != 1
        || (!card
            && (!notice.content.starts_with("-# ")
                || notice
                    .content
                    .chars()
                    .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))))
    {
        return unavailable("session notice requires version 1 and one inline subtext line");
    }
    let channel = match row
        .target
        .strip_prefix("channel:")
        .unwrap_or(&row.target)
        .parse::<u64>()
    {
        Ok(id) if id != 0 => ChannelId::new(id),
        _ => return unavailable("session notice requires an explicit Discord channel id"),
    };
    let provider = match crate::services::chat::session_notice_delivery::channel_provider(
        registry,
        channel,
        notice.provider_hint.as_deref(),
    )
    .await
    {
        Ok(provider) => provider,
        Err(error) => return unavailable(error),
    };
    let options = ManualOutboundOptions {
        notice: card,
        allow_unbound_internal_channel: true,
        trusted_internal_outbox: true,
        channel_owner_provider: Some(provider.clone()),
        ..Default::default()
    };
    let content = if card {
        delivery_content(&row.content, &row.source, row.reason_code.as_deref())
    } else if crate::services::message_outbox::is_non_turn_operational_alert(
        &row.source,
        row.reason_code.as_deref(),
    ) {
        crate::domain::outbound::alert_origin::prepend_inline_operational_alert_origin(
            &notice.content,
        )
    } else {
        notice.content
    };
    let (correlation_id, semantic_event_id) = row.delivery_ids();
    attempt_manual_delivery(
        registry,
        Some(pg_pool),
        (&row.target, &content, &row.source, provider.as_str()),
        (
            None,
            Some(crate::domain::outbound::key::ManualOutboundDeliveryId {
                correlation_id: &correlation_id,
                semantic_event_id: &semantic_event_id,
            }),
        ),
        options,
    )
    .await
}
