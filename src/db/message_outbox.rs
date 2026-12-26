use sqlx::postgres::{PgArguments, PgQueryResult, PgRow};
use sqlx::query::QueryScalar;
use sqlx::{AssertSqlSafe, PgConnection, PgPool, Postgres};

use crate::domain::outbound::outbox::OutboxMessage;
use routine_incident::Lease;

pub(crate) mod notice;
pub mod routine_incident;

pub(crate) struct NewRow<'a> {
    pub message: OutboxMessage<'a>,
    pub dedupe_key: Option<&'a str>,
    pub dedupe_ttl_secs: i64,
    pub attachment: (Option<&'a str>, Option<&'a str>, Option<&'a [u8]>),
    pub session_notice: Option<serde_json::Value>,
    pub output_origin: Option<serde_json::Value>,
    pub producer_turn_nonce: Option<&'a str>,
}

impl<'a> NewRow<'a> {
    fn bind(
        self,
        query: QueryScalar<'a, Postgres, i64, PgArguments>,
    ) -> QueryScalar<'a, Postgres, i64, PgArguments> {
        let (filename, content_type, data) = self.attachment;
        query
            .bind(self.message.target)
            .bind(self.message.content)
            .bind(self.message.bot)
            .bind(self.message.source)
            .bind(self.message.reason_code)
            .bind(self.message.session_key)
            .bind(self.dedupe_key)
            .bind(self.dedupe_ttl_secs)
            .bind(filename)
            .bind(content_type)
            .bind(data)
            .bind(self.session_notice)
            .bind(self.output_origin)
            .bind(self.producer_turn_nonce)
    }
}

pub(crate) async fn insert_or_reuse(
    connection: &mut PgConnection,
    row: NewRow<'_>,
) -> Result<i64, sqlx::Error> {
    row.bind(sqlx::query_scalar(
        "INSERT INTO message_outbox
         (target, content, bot, source, reason_code, session_key, dedupe_key, dedupe_expires_at,
          attachment_filename, attachment_content_type, attachment_data, session_notice, output_origin,
          producer_turn_nonce)
         VALUES ($1, $2, $3, $4, $5, $6, $7,
                 CASE WHEN $8::BIGINT > 0 THEN NOW() + ($8::BIGINT * INTERVAL '1 second') END,
                 $9, $10, $11, $12, $13, $14)
         ON CONFLICT (dedupe_key)
             WHERE dedupe_key IS NOT NULL AND status NOT IN ('failed', 'cancelled')
         DO UPDATE SET dedupe_expires_at = CASE WHEN EXCLUDED.dedupe_expires_at IS NOT NULL
                                                THEN message_outbox.dedupe_expires_at END
          WHERE (message_outbox.output_origin->'origin') IS NOT DISTINCT FROM (excluded.output_origin->'origin')
          RETURNING id",
    ))
    .fetch_one(connection)
    .await
}

pub(crate) async fn insert_unless_duplicate(
    connection: &mut PgConnection,
    row: NewRow<'_>,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query(
        "UPDATE message_outbox
            SET dedupe_key = NULL,
                dedupe_expires_at = NULL
          WHERE dedupe_key = $1
            AND status NOT IN ('failed', 'cancelled')
            AND dedupe_expires_at <= NOW()",
    )
    .bind(row.dedupe_key)
    .execute(&mut *connection)
    .await?;
    row.bind(sqlx::query_scalar(
        "INSERT INTO message_outbox
         (target, content, bot, source, reason_code, session_key, dedupe_key, dedupe_expires_at,
          attachment_filename, attachment_content_type, attachment_data, session_notice, output_origin,
          producer_turn_nonce)
         VALUES ($1, $2, $3, $4, $5, $6, $7,
                 CASE WHEN $8::BIGINT > 0 THEN NOW() + ($8::BIGINT * INTERVAL '1 second') END,
                 $9, $10, $11, $12, $13, $14)
         ON CONFLICT (dedupe_key)
             WHERE dedupe_key IS NOT NULL AND status NOT IN ('failed', 'cancelled')
         DO NOTHING
         RETURNING id",
    ))
    .fetch_optional(connection)
    .await
}

pub async fn replace_pending_body(
    connection: &mut PgConnection,
    id: i64,
    content: &str,
    bot: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE message_outbox SET content = $2, bot = $3 WHERE id = $1 AND status = 'pending'",
    )
    .bind(id)
    .bind(content)
    .bind(bot)
    .execute(connection)
    .await
    .map(drop)
}

pub const ORDERED: &str = " AND NOT EXISTS (
    SELECT 1 FROM message_outbox prior WHERE message_outbox.session_key LIKE 'remote-request:%'
      AND prior.id < message_outbox.id AND prior.status IN ('pending','processing')
      AND prior.session_key LIKE 'remote-request:%'
      AND split_part(prior.session_key, ':', 2)=split_part(message_outbox.session_key, ':', 2))";

pub async fn claim_pending(
    pool: &PgPool,
    claim_owner: &str,
    stale_secs: i64,
    (routing_source, routing_stale_secs): (&str, i64),
) -> Result<Vec<PgRow>, sqlx::Error> {
    sqlx::query(AssertSqlSafe(format!(
        "WITH capability AS MATERIALIZED (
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
                  mo.attachment_filename, mo.attachment_content_type, mo.attachment_data",
    )))
    .bind(stale_secs)
    .bind(claim_owner)
    .bind(routing_source)
    .bind(routing_stale_secs)
    .fetch_all(pool)
    .await
}

pub async fn holds_lease(pool: &PgPool, lease: Lease<'_>) -> Result<bool, sqlx::Error> {
    let held = sqlx::query(
        "UPDATE message_outbox SET delivery_fence_checked_at = NOW()
          WHERE id = $1 AND claim_owner = $2 AND claimed_at = $3 AND status = 'processing'",
    )
    .bind(lease.id)
    .bind(lease.claim_owner)
    .bind(lease.claimed_at)
    .execute(pool)
    .await?;
    Ok(held.rows_affected() == 1)
}

pub async fn settle(
    pool: &PgPool,
    lease: Lease<'_>,
    status: &str,
    error: Option<&str>,
    retry_count: i64,
    backoff_secs: Option<i64>,
) -> Result<bool, sqlx::Error> {
    let settled = sqlx::query(
        "UPDATE message_outbox
            SET status = CASE WHEN $4='failed' AND starts_with(reason_code,'remote_agent.') THEN 'held' ELSE $4 END,
                dedupe_expires_at = CASE WHEN $4='failed' AND starts_with(reason_code,'remote_agent.') THEN NULL ELSE dedupe_expires_at END,
                sent_at = CASE WHEN $4 = 'sent' THEN NOW() ELSE sent_at END,
                attachment_filename = CASE WHEN $4 <> 'sent' THEN attachment_filename END,
                attachment_content_type = CASE WHEN $4 <> 'sent' THEN attachment_content_type END,
                attachment_data = CASE WHEN $4 <> 'sent' THEN attachment_data END,
                error = $5,
                retry_count = $6,
                next_attempt_at = NOW() + ($7::bigint * INTERVAL '1 second'),
                claimed_at = NULL,
                claim_owner = NULL
          WHERE id = $1
            AND claim_owner = $2
            AND claimed_at = $3",
    )
    .bind(lease.id)
    .bind(lease.claim_owner)
    .bind(lease.claimed_at)
    .bind(status)
    .bind(error)
    .bind(retry_count)
    .bind(backoff_secs)
    .execute(pool)
    .await?;
    Ok(settled.rows_affected() > 0)
}

pub async fn hold(pool: &PgPool, lease: Lease<'_>, error: &str) -> Result<bool, sqlx::Error> {
    let held = sqlx::query(
        "UPDATE message_outbox
            SET status = 'held', error = $4, claim_owner = NULL, claimed_at = NULL
          WHERE id = $1 AND status = 'processing' AND claim_owner = $2 AND claimed_at = $3",
    )
    .bind(lease.id)
    .bind(lease.claim_owner)
    .bind(lease.claimed_at)
    .bind(error)
    .execute(pool)
    .await?;
    Ok(held.rows_affected() == 1)
}

pub async fn delete_sent(pool: &PgPool) -> Result<PgQueryResult, sqlx::Error> {
    sqlx::query(
        "DELETE FROM message_outbox
          WHERE sent_at < NOW() - INTERVAL '7 days'
            AND NOT (dedupe_key IS NOT NULL AND dedupe_expires_at IS NULL)",
    )
    .execute(pool)
    .await
}

pub(crate) async fn delete_expired(pool: &PgPool) -> Result<(u64, u64, u64), sqlx::Error> {
    let held = sqlx::query(
        "DELETE FROM message_outbox
          WHERE status = 'held'
            AND dedupe_expires_at IS NOT NULL
            AND dedupe_expires_at <= NOW()",
    )
    .execute(pool)
    .await?
    .rows_affected();
    let failed = sqlx::query(
        "DELETE FROM message_outbox m
          WHERE m.status IN ('failed', 'cancelled')
            AND m.created_at < NOW() - INTERVAL '7 days'
            AND NOT EXISTS (SELECT 1 FROM intake_session_owners o
                             WHERE o.routing_notice_outbox_id = m.id)",
    )
    .execute(pool)
    .await?
    .rows_affected();
    let sent = sqlx::query(
        "DELETE FROM message_outbox
          WHERE status = 'sent'
            AND created_at < NOW() - INTERVAL '30 days'
            AND NOT (dedupe_key IS NOT NULL AND dedupe_expires_at IS NULL)",
    )
    .execute(pool)
    .await?
    .rows_affected();
    Ok((held, failed, sent))
}
