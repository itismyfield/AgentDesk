use crate::domain::ids::ChannelId;
use crate::domain::outbound::{alert_origin, outbox::CARD_NOTICE_VERSION};
use crate::server::outbox_worker::settle::last_try;
use crate::services::chat::delegation_card::deliver_notice;
use crate::services::message_outbox::is_non_turn_operational_alert;
use sqlx::PgPool;

use super::super::PendingMessageOutboxRow;
use crate::services::chat::outbound::send_gate::{ManualDeliveryAttempt, attempt_manual_delivery};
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

fn channel(row: &PendingMessageOutboxRow) -> Option<ChannelId> {
    let target = row.target.strip_prefix("channel:").unwrap_or(&row.target);
    let id = target.parse().ok().filter(|id| *id != 0)?;
    Some(ChannelId::new(id))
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
    if raw["version"] == CARD_NOTICE_VERSION {
        let Some(channel) = channel(row) else {
            return Some(unavailable("notice card requires a channel"));
        };
        let to = (channel, &*row.bot, last_try(row.retry_count));
        let sent = deliver_notice(registry, pg_pool, row.lease(), to, raw);
        let sent = adk_runtime::services::observability::ops_alerts::untracked(sent).await;
        return Some(sent.map(|id| {
            let body = serde_json::json!({"ok":true,"message_id":id.to_string()});
            ("200 OK", body.to_string())
        }));
    }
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
    let Some(channel) = channel(row) else {
        return unavailable("session notice requires an explicit Discord channel id");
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
    deliver_with_bot(registry, pg_pool, row, provider.as_str(), owner).await
}

pub(super) fn delivery_content(content: &str, source: &str, reason_code: Option<&str>) -> String {
    if is_non_turn_operational_alert(source, reason_code) {
        alert_origin::prepend_operational_alert_origin(content)
    } else {
        content.to_string()
    }
}

pub(super) fn delivery_options(
    row: &PendingMessageOutboxRow,
) -> Result<crate::services::chat::outbound::send_gate::ManualOutboundOptions, &'static str> {
    Ok(
        crate::services::chat::outbound::send_gate::ManualOutboundOptions {
            allow_unbound_internal_channel: true,
            trusted_internal_outbox: true,
            channel_owner_provider: if row.source
                == crate::services::message_outbox::LIFECYCLE_NOTIFIER_SOURCE
                && row.reason_code.as_deref() == Some("lifecycle.background_task_complete")
            {
                Some(
                    crate::domain::provider::ProviderKind::from_str(&row.bot)
                        .ok_or("background completion requires its provider bot")?,
                )
            } else {
                None
            },
            ..Default::default()
        },
    )
}

pub(super) async fn deliver_with_bot(
    registry: &HealthRegistry,
    pg_pool: &PgPool,
    row: &PendingMessageOutboxRow,
    bot: &str,
    marked: Option<(crate::domain::provider::ProviderKind, &str)>,
) -> ManualDeliveryAttempt {
    let mut options =
        delivery_options(row).map_err(|error| ("400 Bad Request", error.to_owned()))?;
    let (correlation_id, semantic_event_id) = row.delivery_ids();
    let (title, body) = super::routing_notice::notice(row).unzip();
    let title = title.as_deref();
    let session = marked.is_some();
    let display = marked.and_then(|(owner, text)| {
        options.channel_owner_provider = Some(owner);
        title.is_none().then_some(text)
    });
    let reason = row.reason_code.as_deref();
    let content = match display {
        None => delivery_content(body.unwrap_or(&row.content), &row.source, reason),
        Some(text) if is_non_turn_operational_alert(&row.source, reason) => {
            alert_origin::prepend_inline_operational_alert_origin(text)
        }
        Some(text) => text.into(),
    };
    let delivery = attempt_manual_delivery(
        registry,
        Some(pg_pool),
        (&row.target, &content, &row.source, bot),
        (
            title.filter(|_| crate::domain::message_split::discord_message_units(&content) <= 2000),
            Some(crate::domain::outbound::key::ManualOutboundDeliveryId {
                correlation_id: &correlation_id,
                semantic_event_id: &semantic_event_id,
            }),
        ),
        options,
    );
    if session {
        delivery.await
    } else {
        adk_runtime::services::observability::ops_alerts::untracked(delivery).await
    }
}
