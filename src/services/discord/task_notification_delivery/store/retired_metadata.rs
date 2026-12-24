//! Exact existing-card edit authority for retirement; POST receipts stay unchanged.

use super::super::{TaskCardPayload, content_hash};
use super::*;

pub(in crate::services::discord::task_notification_delivery) async fn claim_retired_metadata(
    pool: Option<&PgPool>,
    scope: &TaskCardScope,
    payload: &TaskCardPayload,
    bot_key: &str,
    message_id: u64,
) -> Result<Option<(ClaimedCard, String)>, String> {
    claim_pg(required_store(pool)?, scope, payload, bot_key, message_id).await
}

async fn claim_pg(
    pool: &PgPool,
    scope: &TaskCardScope,
    payload: &TaskCardPayload,
    bot_key: &str,
    message_id: u64,
) -> Result<Option<(ClaimedCard, String)>, String> {
    let row = sqlx::query(
        "SELECT session_key, event_key, terminal_delivery_fingerprint,
                revision, update_count, rendered_content, content_hash
         FROM task_notification_card_state
         WHERE channel_id = $1 AND provider = $2 AND delivery_state = 'card_posted'
           AND discord_message_id = $6 AND bot_key = $7
           AND ((session_key = $3 AND event_key = $4)
                OR ($5::VARCHAR IS NOT NULL AND terminal_delivery_fingerprint = $5))",
    )
    .bind(db_id(scope.channel_id, "channel_id")?)
    .bind(&scope.provider)
    .bind(&scope.session_key)
    .bind(&scope.event_key)
    .bind(&scope.terminal_delivery_fingerprint)
    .bind(db_id(message_id, "message_id")?)
    .bind(bot_key)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("load task-card metadata projection: {error}"))?;
    let Some(row) = row else { return Ok(None) };
    let content: String = row.get("rendered_content");
    let count =
        u64::try_from(row.get::<i64, _>("update_count")).map_err(|error| error.to_string())?;
    let Some(visible) = super::super::retired_metadata::without_metadata(&content, payload, count)
    else {
        return Ok(None);
    };
    let actual_scope = TaskCardScope {
        channel_id: scope.channel_id,
        provider: scope.provider.clone(),
        session_key: row.get("session_key"),
        event_key: row.get("event_key"),
        terminal_delivery_fingerprint: row.get("terminal_delivery_fingerprint"),
    };
    let hash: String = row.get("content_hash");
    if hash != content_hash(&content) {
        return Ok(None);
    }
    let revision: i32 = row.get("revision");
    let owner = uuid::Uuid::new_v4().to_string();
    let row = sqlx::query(
        "UPDATE task_notification_card_state
         SET lease_owner = $9, lease_expires_at = NOW() + make_interval(secs => $10),
             updated_at = NOW()
         WHERE channel_id = $1 AND provider = $2 AND session_key = $3 AND event_key = $4
           AND delivery_state = 'card_posted' AND discord_message_id = $5
           AND bot_key = $6 AND revision = $7 AND content_hash = $8
           AND (lease_owner IS NULL OR lease_expires_at <= NOW())
         RETURNING bot_key, discord_nonce, revision, update_count, rendered_content, post_started_at",
    )
    .bind(db_id(actual_scope.channel_id, "channel_id")?)
    .bind(&actual_scope.provider)
    .bind(&actual_scope.session_key)
    .bind(&actual_scope.event_key)
    .bind(db_id(message_id, "message_id")?)
    .bind(bot_key)
    .bind(revision)
    .bind(&hash)
    .bind(&owner)
    .bind(LEASE_SECONDS)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("claim task-card metadata edit: {error}"))?;
    row.map(|row| {
        claimed_from_row(&actual_scope, owner, &row, ClaimAction::Edit { message_id })
            .map(|claim| (claim, visible))
    })
    .transpose()
}
