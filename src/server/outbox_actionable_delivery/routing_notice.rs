//! Routing notices post only through their owner pointer, stored nonce and cursor.

use sqlx::PgPool;

use super::PendingMessageOutboxRow;
use crate::services::cluster::intake_router_hook::owner_record::event::{self, Step};
use crate::services::discord::health::HealthRegistry;

/// Terminal for the outbox row; the owner pointer keeps the original event identity.
pub(super) const UNRESOLVED: &str = "409 Conflict";

pub(super) async fn deliver(
    registry: &HealthRegistry,
    pg_pool: &PgPool,
    row: &PendingMessageOutboxRow,
) -> (String, String) {
    let event = match event::begin_post(pg_pool, row.id).await {
        Ok(Step::Post(event)) => event,
        Ok(Step::Sent(message_id)) => return sent(&message_id),
        Ok(Step::Uncertain) => {
            return (
                UNRESOLVED.into(),
                "routing notice may already be visible; not reposting".into(),
            );
        }
        Ok(Step::Unowned) => {
            return (
                UNRESOLVED.into(),
                "routing notice has no owner pointer".into(),
            );
        }
        Err(error) => return ("503 Service Unavailable".into(), error.to_string()),
    };
    let Some(channel) = event
        .target
        .strip_prefix("channel:")
        .and_then(|id| id.parse::<u64>().ok())
        .filter(|id| *id != 0)
    else {
        return (
            UNRESOLVED.into(),
            "routing notice target is not a channel".into(),
        );
    };
    let nonce = event.nonce.clone();
    let content =
        crate::domain::outbound::alert_origin::prepend_operational_alert_origin(&event.content);
    let message_id = match crate::services::discord::outbound::send_gate::post_routing_notice(
        registry, channel, &content, &event.bot, &nonce,
    )
    .await
    {
        Ok(message_id) => message_id,
        Err((status, error)) => return (status.into(), error),
    };
    match event::record_sent(pg_pool, row.id, &event.nonce, &message_id).await {
        Ok(true) => sent(&message_id),
        Ok(false) => (
            "503 Service Unavailable".into(),
            "routing notice cursor was not posting".into(),
        ),
        Err(error) => ("503 Service Unavailable".into(), error.to_string()),
    }
}

pub(super) async fn deliver_owned(
    registry: &HealthRegistry,
    pool: &PgPool,
    row: &PendingMessageOutboxRow,
    owner: adk_runtime::services::remote_agent_mailbox::Destination,
) -> (String, String) {
    use crate::services::discord::outbound::send_gate;
    let withheld = || {
        (
            "422 Unprocessable Entity".into(),
            "stored notice withheld or unconfirmed".into(),
        )
    };
    if row.target != format!("channel:{}", owner.channel)
        || row.bot != owner.bot.to_string()
        || !matches!(&row.attachment, Ok(None))
    {
        return withheld();
    }
    let http = match send_gate::resolve_original_bot_http(
        registry,
        (owner.channel, owner.guild, owner.bot),
    )
    .await
    {
        Ok(http) => http,
        Err(status) => {
            return (
                status.into(),
                "original notice destination unavailable".into(),
            );
        }
    };
    match sqlx::query(
        "UPDATE message_outbox SET status='held',error='notice post unconfirmed'
        WHERE id=$1 AND status='processing' AND claim_owner=$2 AND claimed_at=$3",
    )
    .bind(row.id)
    .bind(&row.claim_owner)
    .bind(row.claimed_at)
    .execute(pool)
    .await
    {
        Ok(result) if result.rows_affected() == 1 => (),
        Ok(_) => return withheld(),
        Err(error) => return ("503 Service Unavailable".into(), error.to_string()),
    }
    let content =
        crate::domain::outbound::alert_origin::prepend_operational_alert_origin(&row.content);
    match tokio::time::timeout(
        std::time::Duration::from_secs(5),
        send_gate::post_stored_notice(http, owner.channel, &content, &owner.nonce, true),
    )
    .await
    {
        Ok(Ok(message_id)) => sent(&message_id),
        _ => withheld(),
    }
}

fn sent(message_id: &str) -> (String, String) {
    (
        "200 OK".into(),
        serde_json::json!({"ok": true, "message_id": message_id}).to_string(),
    )
}
