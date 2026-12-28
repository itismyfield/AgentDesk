#[cfg(unix)]
use super::{OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe};
#[cfg(unix)]
use crate::domain::ids::{ChannelId, MessageId};

pub const SOURCE: &str = "lifecycle_notifier";
pub const REASON: &str = "hosted.recovery_refusal";
pub const CORRELATION: &str = "hosted-recovery-refusal";

#[cfg(unix)]
pub async fn enqueue(
    pool: &sqlx::PgPool,
    provider: &str,
    channel: ChannelId,
    anchor: MessageId,
    claim: u64,
    message: &str,
) -> Result<i64, String> {
    enqueue_outbox_pg_returning_id_with_persistent_dedupe(
        pool,
        OutboxMessage {
            target: &format!("channel:{}", channel.get()),
            content: message,
            bot: provider,
            source: SOURCE,
            reason_code: Some(REASON),
            session_key: Some(&format!("{CORRELATION}:{}:claim-{claim}", anchor.get())),
        },
    )
    .await
    .map_err(|error| error.to_string())
}
