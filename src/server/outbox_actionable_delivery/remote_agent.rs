use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sqlx::PgPool;

use super::PendingMessageOutboxRow;
use crate::services::discord::{health::HealthRegistry, outbound::send_gate};
use adk_runtime::services::remote_agent_mailbox as mailbox;

const WITHHELD: &str = "409 Conflict";
const UNAVAILABLE: &str = "503 Service Unavailable";

fn status(status: &str, detail: &str) -> (String, String) {
    (status.into(), detail.into())
}

fn sent(message_id: &str) -> (String, String) {
    status(
        "200 OK",
        &serde_json::json!({"ok": true, "message_id": message_id}).to_string(),
    )
}

pub(super) async fn deliver(
    registry: &HealthRegistry,
    pool: &PgPool,
    row: &PendingMessageOutboxRow,
) -> (String, String) {
    let stored = match mailbox::delivery(pool, row.id).await {
        Ok(Some(stored)) => stored,
        Ok(None) => return status(WITHHELD, "remote mailbox outbox has no matching owner"),
        Err(_) => return status(UNAVAILABLE, "remote mailbox read unavailable"),
    };
    if let Some(id) = stored.message_id_sent {
        return sent(&id);
    }
    if stored.delivery_state != "pending" {
        return status(WITHHELD, "remote mailbox post outcome is unresolved");
    }
    let numbers = (
        &stored.origin_channel_id,
        &stored.origin_guild_id,
        &stored.reply_bot_identity,
    );
    let (Ok(channel), Ok(guild), Ok(bot)) =
        (numbers.0.parse(), numbers.1.parse(), numbers.2.parse())
    else {
        return status(WITHHELD, "remote mailbox destination was not verified");
    };
    let port = match send_gate::remote_mailbox_port(registry, (channel, guild, bot)).await {
        Ok(port) => port,
        Err(code) => return status(code, "original mailbox channel or bot unavailable"),
    };
    let current = match mailbox::begin_delivery(pool, row.id).await {
        Ok(Some(current)) => current,
        Ok(None) => return status(WITHHELD, "remote mailbox outbox no longer matches"),
        Err(_) => return status(UNAVAILABLE, "remote mailbox send fence unavailable"),
    };
    if let Some(id) = current.message_id_sent {
        return sent(&id);
    }
    if current.delivery_state != "pending"
        || current.request_id != stored.request_id
        || current.origin_channel_id != stored.origin_channel_id
        || current.origin_guild_id != stored.origin_guild_id
        || current.reply_bot_identity != stored.reply_bot_identity
    {
        return status(WITHHELD, "remote mailbox post outcome is unresolved");
    }
    if current
        .started_at
        .is_none_or(|started| chrono::Utc::now() - started >= chrono::Duration::seconds(55))
    {
        if mailbox::mark_delivery_unknown(pool, row.id).await.is_err() {
            return status(UNAVAILABLE, "remote mailbox outcome storage unavailable");
        }
        return status(WITHHELD, "remote mailbox post window elapsed");
    }
    let nonce = format!(
        "ra_{}",
        URL_SAFE_NO_PAD.encode(current.request_id.as_bytes())
    );
    let message =
        crate::domain::outbound::alert_origin::prepend_operational_alert_origin(&current.content);
    let posted = port.post(&message, &nonce).await;
    let id = match posted {
        Ok(id) => id,
        Err(code) => {
            if (code == WITHHELD || row.retry_count >= 7)
                && mailbox::mark_delivery_unknown(pool, row.id).await.is_err()
            {
                return status(UNAVAILABLE, "remote mailbox outcome storage unavailable");
            }
            return status(code, "remote mailbox Discord post unconfirmed");
        }
    };
    match mailbox::record_delivery(pool, row.id, id).await {
        Ok(true) => sent(&id.to_string()),
        _ => status(UNAVAILABLE, "remote mailbox receipt not persisted"),
    }
}

pub(super) fn failure_action(
    retry_count: i64,
    status: &str,
) -> super::super::MessageOutboxFailureAction {
    use super::super::MessageOutboxFailureAction;
    if status == UNAVAILABLE && retry_count < 8 {
        MessageOutboxFailureAction::Retry {
            retry_count: retry_count + 1,
            backoff_secs: 4,
        }
    } else {
        MessageOutboxFailureAction::Fail { retry_count }
    }
}
