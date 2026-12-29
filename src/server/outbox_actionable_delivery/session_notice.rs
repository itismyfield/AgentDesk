use crate::domain::ids::ChannelId;
use sqlx::PgPool;

use super::super::PendingMessageOutboxRow;
use crate::services::chat::outbound::send_gate::ManualDeliveryAttempt;
use crate::services::chat::status::HealthRegistry;

#[derive(serde::Deserialize)]
struct SessionNotice {
    version: u8,
    provider_hint: Option<String>,
    content: String,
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
    if notice.version != 1
        || !notice.content.starts_with("-# ")
        || notice
            .content
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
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
    let owner = Some((provider.clone(), notice.content.as_str()));
    super::deliver_with_bot(registry, pg_pool, row, provider.as_str(), owner).await
}
