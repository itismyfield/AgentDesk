use crate::services::message_outbox::{
    OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe,
};
use sha2::{Digest, Sha256};

const TEXT: &str = "설정을 적용하려고 작업을 잠시 멈췄어요. 같은 대화에서 자동으로 이어가요. 따로 하실 일은 없어요.";

pub async fn interrupted(
    pool: &sqlx::PgPool,
    provider: &str,
    channel: u64,
    episode: &str,
) -> Result<i64, String> {
    let stable = serde_json::to_vec(&(provider, channel, episode)).map_err(|e| e.to_string())?;
    let key = format!("effort-restart:{:x}", Sha256::digest(stable));
    let text = crate::domain::outbound::alert_origin::prepend_operational_alert_origin(TEXT);
    let message = OutboxMessage {
        target: &format!("channel:{channel}"),
        content: &text,
        bot: provider,
        source: "lifecycle_notifier",
        reason_code: Some("effort.restart_interrupted"),
        session_key: Some(&key),
    };
    let staged = enqueue_outbox_pg_returning_id_with_persistent_dedupe(pool, message).await;
    staged.map_err(|error| error.to_string())
}
