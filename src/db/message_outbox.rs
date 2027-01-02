use sqlx::postgres::{PgQueryResult, PgRow};
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, PgConnection, PgPool, Row};

use crate::domain::outbound::outbox::{CARD_ITEMS, CardNotice, OutboxMessage};
use routine_incident::Lease;

macro_rules! leased_update {
    ($lease:ident, $set:literal, $condition:literal) => {
        sqlx::query(concat!(
            "UPDATE message_outbox SET ",
            $set,
            " WHERE id = $1 AND claim_owner = $2 AND claimed_at = $3",
            $condition
        ))
        .bind($lease.id)
        .bind($lease.claim_owner)
        .bind($lease.claimed_at)
    };
}

pub(crate) mod notice;
pub mod routine_incident;
pub mod setup_notice;

pub(crate) struct NewRow<'a> {
    pub message: OutboxMessage<'a>,
    pub dedupe_key: Option<&'a str>,
    pub dedupe_ttl_secs: i64,
    pub session_notice: Option<serde_json::Value>,
    pub output_origin: Option<serde_json::Value>,
    pub producer_turn_nonce: Option<&'a str>,
}

macro_rules! insert_message {
    ($row:ident, $conflict:literal) => {
        sqlx::query_scalar(concat!(
            "INSERT INTO message_outbox
             (target, content, bot, source, reason_code, session_key, dedupe_key, dedupe_expires_at,
              session_notice, output_origin, producer_turn_nonce)
             VALUES ($1, $2, $3, $4, $5, $6, $7,
                     CASE WHEN $8::BIGINT > 0 THEN NOW() + ($8::BIGINT * INTERVAL '1 second') END,
                     $9, $10, $11)
             ON CONFLICT (dedupe_key)
                 WHERE dedupe_key IS NOT NULL AND status NOT IN ('failed', 'cancelled') ",
            $conflict, " RETURNING id"
        ))
        .bind($row.message.target)
        .bind($row.message.content)
        .bind($row.message.bot)
        .bind($row.message.source)
        .bind($row.message.reason_code)
        .bind($row.message.session_key)
        .bind($row.dedupe_key)
        .bind($row.dedupe_ttl_secs)
        .bind($row.session_notice)
        .bind($row.output_origin)
        .bind($row.producer_turn_nonce)
    };
}

pub(crate) async fn insert_or_reuse(
    connection: &mut PgConnection,
    row: NewRow<'_>,
) -> Result<i64, sqlx::Error> {
    insert_message!(
        row,
        "DO UPDATE SET dedupe_expires_at = CASE WHEN EXCLUDED.dedupe_expires_at IS NOT NULL
                                                THEN message_outbox.dedupe_expires_at END
          WHERE (message_outbox.output_origin->'origin') IS NOT DISTINCT FROM (excluded.output_origin->'origin')"
    )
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
    insert_message!(row, "DO NOTHING")
        .fetch_optional(connection)
        .await
}

pub async fn send_once(
    connection: &mut PgConnection,
    (bot, channel): (&str, u64),
    (reason, key): (&str, &str),
    card: &CardNotice,
) -> sqlx::Result<()> {
    let notice = serde_json::to_value(card).map_err(|error| sqlx::Error::Encode(error.into()))?;
    let row = NewRow {
        message: OutboxMessage {
            target: &format!("channel:{channel}"),
            content: &card.plain(),
            bot,
            source: "system",
            reason_code: Some(reason),
            session_key: Some(key),
        },
        dedupe_key: Some(key),
        dedupe_ttl_secs: 0,
        session_notice: Some(notice),
        output_origin: None,
        producer_turn_nonce: None,
    };
    insert_unless_duplicate(connection, row).await?;
    Ok(())
}

pub async fn append_item(
    connection: &mut PgConnection,
    (bot, channel): (&str, u64),
    (reason, key): (&str, &str),
    card: &CardNotice,
) -> sqlx::Result<()> {
    let (cards, open): (i64, Option<i64>) = sqlx::query_as(
        "SELECT count(*), max(id) FILTER (WHERE status IN ('pending', 'processing', 'sent')
                AND bot = $2 AND target = $3 AND jsonb_array_length(session_notice->'items') < $4)
         FROM message_outbox WHERE starts_with(dedupe_key, $1)",
    )
    .bind(key)
    .bind(bot)
    .bind(format!("channel:{channel}"))
    .bind(CARD_ITEMS as i32)
    .fetch_one(&mut *connection)
    .await?;
    let Some(id) = open else {
        let key = format!("{key}{}", cards + 1);
        return send_once(connection, (bot, channel), (reason, &key), card).await;
    };
    sqlx::query(
        "UPDATE message_outbox SET retry_count = 0, next_attempt_at = NULL,
             session_notice = jsonb_set(session_notice, '{items}', session_notice->'items' || $2),
             status = CASE status WHEN 'processing' THEN status ELSE 'pending' END
         WHERE id = $1 AND status IN ('pending', 'processing', 'sent')",
    )
    .bind(id)
    .bind(Json(&card.items))
    .execute(connection)
    .await?;
    Ok(())
}

pub async fn patch_card(
    pool: &PgPool,
    lease: Lease<'_>,
    patch: serde_json::Value,
) -> sqlx::Result<Option<serde_json::Value>> {
    let kept = leased_update!(
        lease,
        "session_notice = COALESCE(session_notice, '{}') || $4",
        " AND status = 'processing' RETURNING session_notice"
    )
    .bind(patch)
    .fetch_optional(pool)
    .await?;
    kept.map(|row| row.try_get(0)).transpose()
}

#[derive(serde::Serialize)]
pub struct LoginRecovery<'a> {
    pub key: String,
    pub project: &'a str,
    pub provider: &'a str,
    pub verified: bool,
    pub hosts: Vec<&'a str>,
}

pub async fn release_dedupe_keys(
    pool: &PgPool,
    recovered: Vec<LoginRecovery<'_>>,
) -> sqlx::Result<()> {
    if !recovered.is_empty() {
        sqlx::query(
            "UPDATE message_outbox m SET dedupe_key = NULL
             FROM jsonb_to_recordset($1::jsonb) AS c(
                 key text, project text, provider text, verified boolean, hosts text[])
             WHERE m.dedupe_key = c.key AND m.status NOT IN ('failed', 'cancelled')
               AND (c.verified OR (
                   SELECT greatest(
                       max(r.started_at) FILTER (WHERE r.outcome IN ('passed', 'rejected')),
                       (SELECT max(t.finished_at) FROM sessions s JOIN turns t USING (session_key)
                        WHERE s.instance_id = ANY(c.hosts) AND t.provider = c.provider
                          AND t.terminal_outcome = 'completed')
                   ) > greatest(m.created_at, max(r.settled_at) FILTER (
                       WHERE r.outcome = 'not_started'
                         AND r.verdict->'report'->>'provider_wait' = 'provider_login'))
                   FROM stage_runs r JOIN project_items i ON i.uid = r.item_uid
                   WHERE i.project_id = c.project AND r.executor->>'provider' = c.provider
               ))",
        )
        .bind(Json(recovered))
        .execute(pool)
        .await?;
    }
    Ok(())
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
      AND prior.attachment_data IS NULL AND prior.session_key LIKE 'remote-request:%'
      AND split_part(prior.session_key, ':', 2)=split_part(message_outbox.session_key, ':', 2))";

pub async fn claim_pending(
    pool: &PgPool,
    claim_owner: &str,
    stale_secs: i64,
    mailbox_stale_secs: i64,
) -> Result<Vec<PgRow>, sqlx::Error> {
    sqlx::query(AssertSqlSafe(format!(
        "WITH candidates AS (
            SELECT id
              FROM message_outbox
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
                        OR claimed_at <= NOW() - ((CASE WHEN starts_with(reason_code,'remote_agent.') THEN $3 ELSE $1 END)::bigint * INTERVAL '1 second')
                    )
                )) AND attachment_data IS NULL{ORDERED}
             ORDER BY id ASC
             FOR UPDATE SKIP LOCKED
             LIMIT 10
        )
        UPDATE message_outbox mo
           SET status = 'processing',
               claimed_at = NOW(),
               claim_owner = $2,
               error = NULL
          FROM candidates
         WHERE mo.id = candidates.id
        RETURNING mo.id, mo.target, mo.content, mo.bot, mo.source, mo.reason_code, mo.session_key, mo.retry_count, mo.claim_owner, mo.claimed_at",
    )))
    .bind(stale_secs)
    .bind(claim_owner)
    .bind(mailbox_stale_secs)
    .fetch_all(pool)
    .await
}

pub async fn holds_lease(pool: &PgPool, lease: Lease<'_>) -> Result<bool, sqlx::Error> {
    let held = leased_update!(
        lease,
        "delivery_fence_checked_at = NOW()",
        " AND status = 'processing'"
    )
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
    let settled = leased_update!(
        lease,
        "status = CASE WHEN $4='failed' AND starts_with(reason_code,'remote_agent.') THEN 'held'
                    WHEN $4='sent' AND jsonb_array_length(session_notice->'items') > (session_notice->>'shown')::int THEN 'pending' ELSE $4 END,
                dedupe_expires_at = CASE WHEN $4='failed' AND starts_with(reason_code,'remote_agent.') THEN NULL ELSE dedupe_expires_at END,
                sent_at = CASE WHEN $4 = 'sent' THEN NOW() ELSE sent_at END,
                error = $5,
                retry_count = $6,
                next_attempt_at = NOW() + ($7::bigint * INTERVAL '1 second'),
                claimed_at = NULL,
                claim_owner = NULL",
        ""
    )
    .bind(status)
    .bind(error)
    .bind(retry_count)
    .bind(backoff_secs)
    .execute(pool)
    .await?;
    Ok(settled.rows_affected() > 0)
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
