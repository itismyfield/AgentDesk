use super::{
    OutboxEnqueueError, OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx,
};
use crate::db::intake_outbox::IntakeOutboxRow;

pub const SOURCE: &str = "lifecycle_notifier";
pub const REASON: &str = "intake.forward_exhausted";
pub const CORRELATION: &str = "intake-forward-exhausted";
const NOTICE: &str = "⚠️ 이 메시지는 다른 노드로 넘겼지만 실행하지 못했어요. 다시 보내 주세요.";

pub(crate) async fn enqueue_on_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    row: &IntakeOutboxRow,
) -> Result<i64, OutboxEnqueueError> {
    enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx(
        tx,
        OutboxMessage {
            target: &format!("channel:{}", row.channel_id),
            content: NOTICE,
            bot: &row.provider,
            source: SOURCE,
            reason_code: Some(REASON),
            session_key: Some(&format!(
                "{CORRELATION}:{}:claim-{}",
                row.user_msg_id, row.id
            )),
        },
    )
    .await
}
