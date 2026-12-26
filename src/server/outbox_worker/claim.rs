use crate::domain::bot_role::UtilityBotRole;
use crate::server::*;
use crate::services::cluster::intake_router_hook::owner_record::event as routing;

const ORDERED: &str = " AND NOT EXISTS (
    SELECT 1 FROM message_outbox prior WHERE message_outbox.session_key LIKE 'remote-request:%'
      AND prior.id < message_outbox.id AND prior.status IN ('pending','processing')
      AND prior.session_key LIKE 'remote-request:%'
      AND split_part(prior.session_key, ':', 2)=split_part(message_outbox.session_key, ':', 2))";

pub(super) async fn next_wakeup_delay(
    pool: &PgPool,
    fallback: std::time::Duration,
    due_retry: std::time::Duration,
) -> Result<std::time::Duration, sqlx::Error> {
    use chrono::{DateTime, Utc};
    let (now, due): (DateTime<Utc>, Option<DateTime<Utc>>) = sqlx::query_as(
        sqlx::AssertSqlSafe(format!("SELECT NOW(), MIN(
             CASE WHEN status = 'pending' THEN COALESCE(next_attempt_at, NOW())
                  ELSE COALESCE(claimed_at + ((CASE WHEN source = $2 OR starts_with(reason_code,'remote_agent.') THEN $3 ELSE $1 END)::bigint
                                            * INTERVAL '1 second'), NOW())
             END
         )
         FROM message_outbox
         WHERE status IN ('pending', 'processing'){ORDERED}")),
    )
    .bind(MESSAGE_OUTBOX_CLAIM_STALE_SECS)
    .bind(routing::SOURCE)
    .bind(routing::RECLAIM_SECONDS)
    .fetch_one(pool)
    .await?;
    Ok(due.map_or(fallback, |due| {
        (due - now)
            .to_std()
            .ok()
            .filter(|delay| !delay.is_zero())
            .unwrap_or(due_retry)
            .min(fallback)
    }))
}

pub(in crate::server) async fn claim_pending_message_outbox_batch_pg(
    pool: &PgPool,
    claim_owner: &str,
) -> Vec<PendingMessageOutboxRow> {
    let rows = match sqlx::query(
        sqlx::AssertSqlSafe(format!("WITH capability AS MATERIALIZED (
            SELECT set_config('agentdesk.outbox_image_consumer_v1', 'enabled', true)
        ), candidates AS (

            SELECT id, attachment_data IS NOT NULL AS image
              FROM message_outbox CROSS JOIN capability
             WHERE ((
                    status = 'pending'
                    AND (
                        next_attempt_at IS NULL
                        OR next_attempt_at <= NOW()
                    )
                 )
                OR (
                    status = 'processing'
                    AND (
                        claimed_at IS NULL
                        OR claimed_at <= NOW() - ((CASE WHEN source = $3 OR starts_with(reason_code,'remote_agent.') THEN $4 ELSE $1 END)::bigint * INTERVAL '1 second')
                    )
                )){ORDERED}
             ORDER BY id ASC
             FOR UPDATE SKIP LOCKED
             LIMIT 10
        ), claimed AS (
            -- Strict id-order prefix that stops before the second image.
            SELECT id FROM (
                SELECT id, COUNT(*) FILTER (WHERE image) OVER (ORDER BY id) AS images
                  FROM candidates
            ) ordered
             WHERE images <= 1
        )
        UPDATE message_outbox mo
           SET status = 'processing',
               claimed_at = NOW(),
               claim_owner = $2,
               error = NULL
          FROM claimed
         WHERE mo.id = claimed.id
        RETURNING mo.id, mo.target, mo.content, mo.bot, mo.source, mo.reason_code, mo.session_key, mo.retry_count, mo.claim_owner, mo.claimed_at,
                  mo.attachment_filename, mo.attachment_content_type, mo.attachment_data")),
    )
    .bind(MESSAGE_OUTBOX_CLAIM_STALE_SECS)
    .bind(claim_owner)
    .bind(routing::SOURCE)
    .bind(routing::RECLAIM_SECONDS)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!("[outbox-pg] failed to claim message_outbox rows: {error}");
            return Vec::new();
        }
    };

    let mut claimed = rows
        .into_iter()
        .filter_map(|row| {
            Some(PendingMessageOutboxRow {
                id: row.try_get::<i64, _>("id").ok()?,
                target: row.try_get::<String, _>("target").ok()?,
                content: row.try_get::<String, _>("content").ok()?,
                bot: UtilityBotRole::canonical_alias(&row.try_get::<String, _>("bot").ok()?)
                    .to_owned(),
                source: row.try_get::<String, _>("source").ok()?,
                reason_code: row.try_get::<Option<String>, _>("reason_code").ok()?,
                session_key: row.try_get::<Option<String>, _>("session_key").ok()?,
                retry_count: row.try_get::<i64, _>("retry_count").unwrap_or(0),
                attachment: crate::services::message_outbox::decode_claimed_attachment(&row),
                claim_owner: row.try_get::<String, _>("claim_owner").ok()?,
                claimed_at: row
                    .try_get::<chrono::DateTime<chrono::Utc>, _>("claimed_at")
                    .ok()?,
            })
        })
        .collect::<Vec<_>>();
    claimed.sort_by_key(|row| row.id);
    claimed
}

pub(in crate::server) async fn holds_claim_lease_pg(
    pool: &PgPool,
    row: &PendingMessageOutboxRow,
) -> Result<bool, sqlx::Error> {
    let held = sqlx::query(
        "UPDATE message_outbox SET delivery_fence_checked_at = NOW()
          WHERE id = $1 AND claim_owner = $2 AND claimed_at = $3 AND status = 'processing'",
    )
    .bind(row.id)
    .bind(&row.claim_owner)
    .bind(row.claimed_at)
    .execute(pool)
    .await?;
    Ok(held.rows_affected() == 1)
}
