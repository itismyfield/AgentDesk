use super::{
    OutboxEnqueueError, OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx,
};
use crate::db::intake_outbox::IntakeOutboxRow;

pub const SOURCE: &str = "lifecycle_notifier";
pub const REASON: &str = "intake.forward_exhausted";
pub const CORRELATION: &str = "intake-forward-exhausted";
pub const OWNER_LOSS: &str = "intake.owner_loss";
pub const OWNER_LOSS_RESEND: &str = "intake.owner_loss_resend";
const NOTICE: &str = "다른 컴퓨터에서 이 글을 처리하지 못했어요. 다시 보내 주세요.";

pub(crate) async fn enqueue_on_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    row: &IntakeOutboxRow,
) -> Result<i64, OutboxEnqueueError> {
    enqueue(tx, row, REASON, CORRELATION, NOTICE).await
}

pub(crate) async fn owner_loss_on_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    row: &IntakeOutboxRow,
) -> Result<i64, OutboxEnqueueError> {
    let reason = if row.verified_human == Some(true)
        && row
            .replay_source_message_ids
            .as_deref()
            .is_none_or(|ids| ids == std::slice::from_ref(&row.user_msg_id))
    {
        OWNER_LOSS_RESEND
    } else {
        OWNER_LOSS
    };
    let notice = "이전 컴퓨터에서 이 글을 처리했는지 확인하지 못했어요. 중복 실행을 막기 위해 멈췄어요. 결과를 확인한 뒤 필요하면 다시 보내 주세요.";
    enqueue(tx, row, reason, reason, notice).await
}

async fn enqueue(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    row: &IntakeOutboxRow,
    reason: &str,
    correlation: &str,
    content: &str,
) -> Result<i64, OutboxEnqueueError> {
    enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx(
        tx,
        OutboxMessage {
            target: &format!("channel:{}", row.channel_id),
            content,
            bot: &row.provider,
            source: SOURCE,
            reason_code: Some(reason),
            session_key: Some(&format!(
                "{correlation}:{}:claim-{}",
                row.user_msg_id, row.id
            )),
        },
    )
    .await
}
