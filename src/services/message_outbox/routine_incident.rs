use sqlx::PgPool;

use super::{
    LIFECYCLE_NOTIFIER_SOURCE, OutboxEnqueueError, OutboxMessage, body_census,
    validate_outbox_source,
};

const SOURCE: &str = "routine-runtime";
const REASON_CODE: &str = "routine_failure_incident";
pub const DELEGATION_ACCEPT: &str = "delegation.accept";
pub const DELEGATION_RESULT: &str = "delegation.result";
const DELEGATION_REASONS: &[&str] = &[DELEGATION_ACCEPT, DELEGATION_RESULT];
/// A `posting` row whose worker is gone after this long is closed as `unknown`.
const ABANDONED_POSTING_SECS: i64 = 10 * 60;

pub async fn enqueue_delegation_card(
    pool: &PgPool,
    origin: &str,
    message: OutboxMessage<'_>,
    dedupe_key: &str,
) -> Result<i64, OutboxEnqueueError> {
    validate_outbox_source(message.source)?;
    let prefix = match message.reason_code {
        Some(DELEGATION_ACCEPT) => "delegation-accept:",
        Some(DELEGATION_RESULT) => "delegation-result:",
        _ => "",
    };
    if prefix.is_empty()
        || origin.is_empty()
        || message.source != LIFECYCLE_NOTIFIER_SOURCE
        || message.session_key != Some(origin)
        || dedupe_key.strip_prefix(prefix) != Some(origin)
    {
        return Err(OutboxEnqueueError::Database(sqlx::Error::Protocol(
            "invalid delegation card identity".into(),
        )));
    }
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 8287))")
        .bind(origin)
        .execute(&mut *tx)
        .await?;
    let existing = sqlx::query_scalar(
        "SELECT id FROM message_outbox
         WHERE source = $1 AND reason_code = $2 AND session_key = $3
         ORDER BY id LIMIT 1",
    )
    .bind(message.source)
    .bind(message.reason_code)
    .bind(origin)
    .fetch_optional(&mut *tx)
    .await?;
    let id = if let Some(id) = existing {
        id
    } else {
        let id = sqlx::query_scalar(
            "INSERT INTO message_outbox
                (target, content, bot, source, reason_code, session_key, dedupe_key, dedupe_expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, NULL)
             RETURNING id",
        )
        .bind(message.target)
        .bind(message.content)
        .bind(message.bot)
        .bind(message.source)
        .bind(message.reason_code)
        .bind(origin)
        .bind(dedupe_key)
        .fetch_one(&mut *tx)
        .await?;
        let census = body_census::capture(message.source);
        body_census::store(&mut tx, id, census.as_ref()).await?;
        id
    };
    tx.commit().await?;
    Ok(id)
}

pub fn is_fenced(source: &str, reason: &str) -> bool {
    (source == SOURCE && reason == REASON_CODE) || is_delegation(source, Some(reason))
}

/// One claimed row's lease; every transition is a CAS on it.
#[derive(Clone, Copy)]
pub struct Lease<'a> {
    pub id: i64,
    pub claim_owner: &'a str,
    pub claimed_at: chrono::DateTime<chrono::Utc>,
}

pub fn is_delegation(source: &str, reason: Option<&str>) -> bool {
    source == super::LIFECYCLE_NOTIFIER_SOURCE
        && reason.is_some_and(|reason| DELEGATION_REASONS.contains(&reason))
}

pub async fn begin_posting(
    pool: &PgPool,
    lease: Lease<'_>,
    (source, reason): (&str, &str),
) -> Result<bool, sqlx::Error> {
    if !is_fenced(source, reason) {
        return Ok(false);
    }
    let changed = sqlx::query(
        "UPDATE message_outbox SET status = 'held', transport_state = 'posting', error = NULL
          WHERE id = $1 AND status = 'processing' AND claim_owner = $2 AND claimed_at = $3
            AND transport_state IS NULL AND source = $4 AND reason_code = $5",
    )
    .bind(lease.id)
    .bind(lease.claim_owner)
    .bind(lease.claimed_at)
    .bind(source)
    .bind(reason)
    .execute(pool)
    .await?;
    Ok(changed.rows_affected() == 1)
}

/// Records the Discord message id on the same row and lease; a slow post the sweep already closed
/// as `unknown` may still be confirmed by the worker that holds its lease.
pub async fn ack(pool: &PgPool, lease: Lease<'_>, message_id: &str) -> Result<bool, sqlx::Error> {
    let changed = sqlx::query(
        "UPDATE message_outbox
            SET status = 'sent', sent_at = NOW(), transport_state = 'acked',
                transport_message_id = $4, error = NULL, claim_owner = NULL, claimed_at = NULL
          WHERE id = $1 AND transport_state IN ('posting', 'unknown')
            AND claim_owner = $2 AND claimed_at = $3",
    )
    .bind(lease.id)
    .bind(lease.claim_owner)
    .bind(lease.claimed_at)
    .bind(message_id)
    .execute(pool)
    .await?;
    Ok(changed.rows_affected() == 1)
}

/// The post may have reached Discord: keep the held fence and never post again.
pub async fn mark_unknown(
    pool: &PgPool,
    lease: Lease<'_>,
    error: &str,
) -> Result<bool, sqlx::Error> {
    let changed = sqlx::query(
        "UPDATE message_outbox SET transport_state = 'unknown', error = $4
          WHERE id = $1 AND transport_state = 'posting' AND claim_owner = $2 AND claimed_at = $3",
    )
    .bind(lease.id)
    .bind(lease.claim_owner)
    .bind(lease.claimed_at)
    .bind(error)
    .execute(pool)
    .await?;
    Ok(changed.rows_affected() == 1)
}

/// The send refused before posting: return the row to the ordinary retry or failure settle.
pub async fn release_not_sent(
    pool: &PgPool,
    lease: Lease<'_>,
    error: &str,
    retry: Option<(i64, i64)>,
) -> Result<bool, sqlx::Error> {
    let (status, retry_count, backoff_secs) = match retry {
        Some((retry_count, backoff_secs)) => ("pending", retry_count, backoff_secs),
        None => ("failed", 0, 0),
    };
    let changed = sqlx::query(
        "UPDATE message_outbox
            SET status = $4, transport_state = NULL, error = $5,
                retry_count = CASE WHEN $4 = 'pending' THEN $6 ELSE retry_count END,
                next_attempt_at = CASE WHEN $4 = 'pending'
                                       THEN NOW() + ($7::BIGINT * INTERVAL '1 second') END,
                claim_owner = NULL, claimed_at = NULL
          WHERE id = $1 AND transport_state = 'posting' AND claim_owner = $2 AND claimed_at = $3",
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
    Ok(changed.rows_affected() == 1)
}

/// A post whose outcome was lost to a restart or an unsaved ack terminates as `unknown`.
pub async fn close_abandoned_posting(pool: &PgPool) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "UPDATE message_outbox
            SET transport_state = 'unknown', error = 'post outcome lost before its ack was stored'
          WHERE transport_state = 'posting'
            AND ((source = $1 AND reason_code = $2) OR (source = $3 AND reason_code = ANY($4)))
            AND claimed_at <= NOW() - ($5::BIGINT * INTERVAL '1 second')",
    )
    .bind(SOURCE)
    .bind(REASON_CODE)
    .bind(super::LIFECYCLE_NOTIFIER_SOURCE)
    .bind(DELEGATION_REASONS)
    .bind(ABANDONED_POSTING_SECS)
    .execute(pool)
    .await?
    .rows_affected())
}
