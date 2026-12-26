use crate::db::message_outbox::{self, ORDERED};
use crate::domain::bot_role::UtilityBotRole;
use crate::server::*;
use crate::services::cluster::intake_router_hook::owner_record::event as routing;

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
    let rows = match message_outbox::claim_pending(
        pool,
        claim_owner,
        MESSAGE_OUTBOX_CLAIM_STALE_SECS,
        (routing::SOURCE, routing::RECLAIM_SECONDS),
    )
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
    message_outbox::holds_lease(pool, row.lease()).await
}
