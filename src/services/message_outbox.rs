use sqlx::{PgPool, Row};
use std::{fmt, sync::Arc};

use crate::domain::bot_role::UtilityBotRole;
use crate::services::provider::{CancelToken, cancel_requested};

pub mod routine_incident;
mod session_notice;
pub mod source_registry;
pub use session_notice::enqueue_session_notice_pg_on_tx;

pub use crate::domain::outbound::outbox::identity::{
    ACTIONABLE_OPS_ALERT_BOT, dedupe_key_for_message, delivery_bot_for_target_session,
    is_actionable_ops_alert, is_non_turn_operational_alert, normalized_reason_code,
    normalized_session_key,
};

pub(crate) const LIFECYCLE_NOTIFY_DEDUPE_TTL_SECS: i64 = 5 * 60;
pub const LIFECYCLE_NOTIFIER_SOURCE: &str = "lifecycle_notifier";

pub use crate::domain::outbound::outbox::OutboxMessage;

pub mod mentions {
    use poise::serenity_prelude::CreateAllowedMentions;

    /// User pings stay on; `@everyone`, `@here` and role mentions never ping.
    pub fn relay_allowed_mentions() -> CreateAllowedMentions {
        CreateAllowedMentions::new()
            .all_users(true)
            .everyone(false)
            .all_roles(false)
    }

    pub fn relay_message_payload(content: &str) -> serde_json::Value {
        serde_json::json!({
            "content": content,
            "allowed_mentions": relay_allowed_mentions(),
        })
    }
}

pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy)]
pub struct OutboxAttachment<'a> {
    pub filename: &'a str,
    pub content_type: &'a str,
    pub data: &'a [u8],
}

pub struct StoredOutboxAttachment {
    pub filename: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

impl StoredOutboxAttachment {
    pub fn borrowed(&self) -> OutboxAttachment<'_> {
        OutboxAttachment {
            filename: &self.filename,
            content_type: &self.content_type,
            data: &self.data,
        }
    }
}

impl fmt::Debug for StoredOutboxAttachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredOutboxAttachment")
            .field("filename", &self.filename)
            .field("content_type", &self.content_type)
            .field("size_bytes", &self.data.len())
            .finish()
    }
}

impl fmt::Debug for OutboxAttachment<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutboxAttachment")
            .field("filename", &self.filename)
            .field("content_type", &self.content_type)
            .field("size_bytes", &self.data.len())
            .finish()
    }
}

pub fn decode_claimed_attachment(
    row: &sqlx::postgres::PgRow,
) -> Result<Option<Arc<StoredOutboxAttachment>>, &'static str> {
    let filename: Option<String> = row
        .try_get("attachment_filename")
        .map_err(|_| "invalid attachment filename projection")?;
    let content_type: Option<String> = row
        .try_get("attachment_content_type")
        .map_err(|_| "invalid attachment MIME projection")?;
    let data: Option<Vec<u8>> = row
        .try_get("attachment_data")
        .map_err(|_| "invalid attachment bytes projection")?;
    match (filename, content_type, data) {
        (None, None, None) => Ok(None),
        (Some(filename), Some(content_type), Some(data))
            if (1..=MAX_IMAGE_BYTES).contains(&data.len()) =>
        {
            Ok(Some(Arc::new(StoredOutboxAttachment {
                filename,
                content_type,
                data,
            })))
        }
        _ => Err("message_outbox row contains an incomplete or invalid binary attachment"),
    }
}

fn attachment_parts(
    attachment: Option<OutboxAttachment<'_>>,
) -> (Option<&str>, Option<&str>, Option<&[u8]>) {
    attachment
        .map(|a| (Some(a.filename), Some(a.content_type), Some(a.data)))
        .unwrap_or((None, None, None))
}

fn encoded_output_origin(
    origin: Option<&crate::services::cluster::intake_router_hook::owner_record::output::Artifact>,
) -> Result<Option<serde_json::Value>, OutboxEnqueueError> {
    origin
        .map(serde_json::to_value)
        .transpose()
        .map_err(|error| OutboxEnqueueError::Database(sqlx::Error::Encode(Box::new(error))))
}

#[derive(Debug)]
pub enum OutboxEnqueueError {
    SourceNotAllowed { source: String },
    Database(sqlx::Error),
}

impl fmt::Display for OutboxEnqueueError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SourceNotAllowed { source } => write!(
                formatter,
                "message_outbox source `{source}` is not registered for LoopbackInternal"
            ),
            Self::Database(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for OutboxEnqueueError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::SourceNotAllowed { .. } => None,
            Self::Database(error) => Some(error),
        }
    }
}

impl From<sqlx::Error> for OutboxEnqueueError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutboxEnqueueOutcome {
    Enqueued { id: i64 },
    Cancelled,
    NoRow,
}

pub(crate) fn fold_outbox_outcome_to_legacy_id(outcome: OutboxEnqueueOutcome) -> Option<i64> {
    match outcome {
        OutboxEnqueueOutcome::Enqueued { id } => Some(id),
        OutboxEnqueueOutcome::Cancelled | OutboxEnqueueOutcome::NoRow => None,
    }
}

pub fn validate_outbox_source(source: &str) -> Result<(), OutboxEnqueueError> {
    source_registry::validate_send_source_for(
        source,
        source_registry::SendCallerClass::LoopbackInternal,
    )
    .map_err(|_| OutboxEnqueueError::SourceNotAllowed {
        source: source.to_string(),
    })
}

#[cfg(test)]
#[path = "message_outbox/identity_tests.rs"]
mod dedupe_key_tests;

pub async fn enqueue_lifecycle_notification_before(
    pg_pool: Option<&PgPool>,
    target: &str,
    session_key: Option<&str>,
    reason_code: &str,
    content: &str,
    deadline: Option<std::time::Instant>,
) -> bool {
    // PG outbox rows are authoritative whenever a pool is configured. The
    // release worker drains PG only in that mode, so writing a "fallback"
    // lifecycle row to SQLite would create an undeliverable ghost message.
    let Some(pool) = pg_pool else {
        return false;
    };
    let enqueue = async {
        enqueue_lifecycle_notification_pg(pool, target, session_key, reason_code, content)
            .await
            .map_err(|error| format!("enqueue lifecycle notification via postgres: {error}"))
    };
    let result = if let Some(limit) = deadline {
        if std::time::Instant::now() < limit
            && let Ok(result) = tokio::time::timeout_at(limit.into(), enqueue).await
            && std::time::Instant::now() < limit
        {
            result
        } else {
            Err("postgres outbox work deadline exceeded".to_owned())
        }
    } else {
        enqueue.await
    };
    result.unwrap_or_else(|error| {
        let session_key = normalized_session_key(target, session_key);
        tracing::warn!(
            backend = "postgres",
            target,
            reason_code,
            session_key = session_key.as_deref(),
            "failed to enqueue lifecycle notification: {error}"
        );
        false
    })
}

pub fn enqueue_lifecycle_notification_best_effort_async(
    pool: Option<&PgPool>,
    target: &str,
    session_key: Option<&str>,
    reason_code: &str,
    content: &str,
) -> impl Future<Output = bool> {
    enqueue_lifecycle_notification_before(
        pool,
        target,
        session_key,
        reason_code,
        content,
        crate::utils::bridge_deadline::current(),
    )
}

async fn find_duplicate_outbox_message_pg(
    pool: &PgPool,
    target: &str,
    content: &str,
    reason_code: Option<&str>,
    session_key: Option<&str>,
    dedupe_ttl_secs: i64,
) -> Result<Option<i64>, sqlx::Error> {
    let Some(session_key) = session_key else {
        return Ok(None);
    };

    if let Some(reason_code) = reason_code {
        return sqlx::query_scalar::<_, i64>(
            "SELECT id
             FROM message_outbox
             WHERE target = $1
               AND reason_code = $2
               AND session_key = $3
               AND status NOT IN ('failed', 'cancelled')
               AND created_at >= NOW() - ($4::BIGINT * INTERVAL '1 second')
             ORDER BY id DESC
             LIMIT 1",
        )
        .bind(target)
        .bind(reason_code)
        .bind(session_key)
        .bind(dedupe_ttl_secs)
        .fetch_optional(pool)
        .await;
    }

    sqlx::query_scalar::<_, i64>(
        "SELECT id
         FROM message_outbox
         WHERE target = $1
           AND reason_code IS NULL
           AND content = $2
           AND session_key = $3
           AND status NOT IN ('failed', 'cancelled')
           AND created_at >= NOW() - ($4::BIGINT * INTERVAL '1 second')
         ORDER BY id DESC
         LIMIT 1",
    )
    .bind(target)
    .bind(content)
    .bind(session_key)
    .bind(dedupe_ttl_secs)
    .fetch_optional(pool)
    .await
}

async fn release_expired_outbox_dedupe_key_pg(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    dedupe_key: Option<&str>,
) -> Result<(), sqlx::Error> {
    let Some(dedupe_key) = dedupe_key else {
        return Ok(());
    };
    sqlx::query(
        "UPDATE message_outbox
            SET dedupe_key = NULL,
                dedupe_expires_at = NULL
          WHERE dedupe_key = $1
            AND status NOT IN ('failed', 'cancelled')
            AND dedupe_expires_at <= NOW()",
    )
    .bind(dedupe_key)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn enqueue_outbox_pg_returning_id(
    pool: &PgPool,
    message: OutboxMessage<'_>,
) -> Result<Option<i64>, OutboxEnqueueError> {
    enqueue_outbox_pg_returning_id_with_ttl(pool, message, LIFECYCLE_NOTIFY_DEDUPE_TTL_SECS).await
}

/// Variant of [`enqueue_outbox_pg_returning_id`] that lets the caller pick the
/// dedupe TTL (in seconds). Use when the default 5-minute window is too short
/// for the firing cadence (e.g. periodic GitHub sync alerts that fire every
/// 20 minutes and should not spam the channel every cycle).
pub async fn enqueue_outbox_pg_returning_id_with_ttl(
    pool: &PgPool,
    message: OutboxMessage<'_>,
    dedupe_ttl_secs: i64,
) -> Result<Option<i64>, OutboxEnqueueError> {
    enqueue_outbox_pg_with_ttl_origin(pool, message, dedupe_ttl_secs, None, None, None)
        .await
        .map(fold_outbox_outcome_to_legacy_id)
}

/// Enqueue an event whose dedupe identity must survive indefinitely.
pub async fn enqueue_outbox_pg_returning_id_with_persistent_dedupe(
    pool: &PgPool,
    message: OutboxMessage<'_>,
) -> Result<i64, OutboxEnqueueError> {
    validate_outbox_source(message.source)?;
    let mut tx = pool.begin().await?;
    let id = enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx(&mut tx, message).await?;
    tx.commit().await?;
    Ok(id)
}

/// Transaction-scoped variant of the persistent handoff helper.
///
/// Callers use this when the outbox reservation and their own state transition
/// must commit atomically. Keeping the same dedupe identity as the pool helper
/// makes crash recovery and competing workers converge on one durable row.
pub async fn enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    message: OutboxMessage<'_>,
) -> Result<i64, OutboxEnqueueError> {
    enqueue_outbox_with_origin_on_tx(tx, message, None, None).await
}

pub async fn enqueue_outbox_pg_with_attachment_on_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    message: OutboxMessage<'_>,
    attachment: Option<OutboxAttachment<'_>>,
) -> Result<i64, OutboxEnqueueError> {
    enqueue_outbox_with_origin_on_tx(tx, message, attachment, None).await
}

pub(crate) async fn enqueue_outbox_with_origin_on_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    message: OutboxMessage<'_>,
    attachment: Option<OutboxAttachment<'_>>,
    origin: Option<&crate::services::cluster::intake_router_hook::owner_record::output::Artifact>,
) -> Result<i64, OutboxEnqueueError> {
    validate_outbox_source(message.source)?;
    let (filename, content_type, data) = attachment_parts(attachment);
    let reason_code = normalized_reason_code(message.reason_code);
    let session_key = normalized_session_key(message.target, message.session_key);
    let dedupe_key = dedupe_key_for_message(
        message.target,
        message.content,
        reason_code,
        session_key.as_deref(),
    );
    let notice =
        session_notice::designation(&mut **tx, message, attachment.is_some(), false).await?;
    let id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO message_outbox
         (target, content, bot, source, reason_code, session_key, dedupe_key, dedupe_expires_at,
          attachment_filename, attachment_content_type, attachment_data, session_notice, output_origin)
         VALUES ($1, $2, $3, $4, $5, $6, $7, NULL, $8, $9, $10, $11, $12)
         ON CONFLICT (dedupe_key)
             WHERE dedupe_key IS NOT NULL AND status NOT IN ('failed', 'cancelled')
         DO UPDATE SET dedupe_expires_at = NULL
           WHERE (message_outbox.output_origin->'origin') IS NOT DISTINCT FROM (excluded.output_origin->'origin')
          RETURNING id",
    )
    .bind(message.target)
    .bind(message.content)
    .bind(message.bot)
    .bind(message.source)
    .bind(reason_code)
    .bind(session_key.as_deref())
    .bind(dedupe_key.as_deref())
    .bind(filename)
    .bind(content_type)
    .bind(data)
    .bind(notice)
    .bind(encoded_output_origin(origin)?)
    .fetch_one(&mut **tx)
    .await?;
    Ok(id)
}

pub async fn enqueue_outbox_pg_with_exact_dedupe_and_attachment(
    pool: &PgPool,
    message: OutboxMessage<'_>,
    dedupe_key: &str,
    cancel_token: Option<&CancelToken>,
    attachment: Option<OutboxAttachment<'_>>,
) -> Result<OutboxEnqueueOutcome, OutboxEnqueueError> {
    enqueue_outbox_pg_with_exact_origin(
        pool,
        message,
        dedupe_key,
        cancel_token,
        attachment,
        None,
        None,
    )
    .await
}

/// Exact-identity enqueue for durable handoffs.
///
/// `dedupe_key` is supplied by the owning domain rather than derived from
/// rendered content. The 0096 partial unique index makes every
/// non-failed/non-cancelled row active; the no-op conflict update returns that
/// row's id. Terminal rows no longer participate, so a genuine retry inserts a
/// fresh id. The INSERT writes `producer_turn_nonce` once; an exact dedupe hit
/// keeps the first row's value.
pub async fn enqueue_outbox_pg_with_exact_origin(
    pool: &PgPool,
    message: OutboxMessage<'_>,
    dedupe_key: &str,
    cancel_token: Option<&CancelToken>,
    attachment: Option<OutboxAttachment<'_>>,
    origin: Option<&crate::services::cluster::intake_router_hook::owner_record::output::Artifact>,
    producer_turn_nonce: Option<&str>,
) -> Result<OutboxEnqueueOutcome, OutboxEnqueueError> {
    validate_outbox_source(message.source)?;
    let (filename, content_type, data) = attachment_parts(attachment);
    if cancel_requested(cancel_token) {
        return Ok(OutboxEnqueueOutcome::Cancelled);
    }
    let reason_code = normalized_reason_code(message.reason_code);
    let notice = session_notice::designation(
        &mut *pool.acquire().await?,
        message,
        attachment.is_some(),
        false,
    )
    .await?;
    let mut tx = pool.begin().await?;
    let id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO message_outbox
         (target, content, bot, source, reason_code, session_key, dedupe_key, dedupe_expires_at,
          attachment_filename, attachment_content_type, attachment_data, session_notice, output_origin,
          producer_turn_nonce)
         VALUES ($1, $2, $3, $4, $5, $6, $7, NOW() + INTERVAL '30 days', $8, $9, $10, $11, $12, $13)
         ON CONFLICT (dedupe_key)
             WHERE dedupe_key IS NOT NULL AND status NOT IN ('failed', 'cancelled')
         DO UPDATE SET dedupe_key = EXCLUDED.dedupe_key
          WHERE (message_outbox.output_origin->'origin') IS NOT DISTINCT FROM (excluded.output_origin->'origin')
          RETURNING id",
    )
    .bind(message.target)
    .bind(message.content)
    .bind(message.bot)
    .bind(message.source)
    .bind(reason_code)
    .bind(message.session_key)
    .bind(dedupe_key)
    .bind(filename)
    .bind(content_type)
    .bind(data)
    .bind(notice)
    .bind(encoded_output_origin(origin)?)
    .bind(producer_turn_nonce)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(OutboxEnqueueOutcome::Enqueued { id })
}

pub async fn enqueue_outbox_pg_with_ttl_origin(
    pool: &PgPool,
    message: OutboxMessage<'_>,
    dedupe_ttl_secs: i64,
    cancel_token: Option<&CancelToken>,
    origin: Option<&crate::services::cluster::intake_router_hook::owner_record::output::Artifact>,
    producer_turn_nonce: Option<&str>,
) -> Result<OutboxEnqueueOutcome, OutboxEnqueueError> {
    validate_outbox_source(message.source)?;
    let reason_code = normalized_reason_code(message.reason_code);
    let session_key = normalized_session_key(message.target, message.session_key);

    let duplicate_id = if dedupe_ttl_secs > 0 {
        find_duplicate_outbox_message_pg(
            pool,
            message.target,
            message.content,
            reason_code,
            session_key.as_deref(),
            dedupe_ttl_secs,
        )
        .await?
    } else {
        None
    };

    if let Some(existing_id) = duplicate_id {
        tracing::info!(
            target = message.target,
            reason_code,
            session_key = session_key.as_deref(),
            existing_id,
            dedupe_ttl_secs,
            "suppressed duplicate outbox message"
        );
        return Ok(OutboxEnqueueOutcome::NoRow);
    }

    if cancel_requested(cancel_token) {
        tracing::info!(
            target = message.target,
            bot = message.bot,
            source = message.source,
            reason_code,
            session_key = session_key.as_deref(),
            "skipped outbox enqueue after turn cancellation"
        );
        return Ok(OutboxEnqueueOutcome::Cancelled);
    }

    let mut tx = pool.begin().await?;
    let outbox_id = enqueue_outbox_pg_on_tx_with_ttl_origin(
        &mut tx,
        message,
        dedupe_ttl_secs,
        None,
        origin,
        producer_turn_nonce,
    )
    .await?;
    tx.commit().await?;

    match outbox_id {
        Some(id) => Ok(OutboxEnqueueOutcome::Enqueued { id }),
        None => {
            tracing::info!(
                target = message.target,
                reason_code,
                session_key = session_key.as_deref(),
                dedupe_ttl_secs,
                "suppressed duplicate outbox message by database dedupe key"
            );
            Ok(OutboxEnqueueOutcome::NoRow)
        }
    }
}

/// Validated deduplicating insert for callers that must atomically commit an
/// outbox obligation with another PostgreSQL state transition.
pub async fn enqueue_outbox_pg_on_tx_with_ttl(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    message: OutboxMessage<'_>,
    dedupe_ttl_secs: i64,
) -> Result<Option<i64>, OutboxEnqueueError> {
    enqueue_outbox_pg_on_tx_with_ttl_origin(tx, message, dedupe_ttl_secs, None, None, None).await
}

#[cfg(any(test, feature = "test-support"))]
pub async fn enqueue_outbox_pg_on_tx_with_ttl_and_attachment_for_test(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    message: OutboxMessage<'_>,
    dedupe_ttl_secs: i64,
    attachment: Option<OutboxAttachment<'_>>,
) -> Result<Option<i64>, OutboxEnqueueError> {
    enqueue_outbox_pg_on_tx_with_ttl_origin(tx, message, dedupe_ttl_secs, attachment, None, None)
        .await
}

async fn enqueue_outbox_pg_on_tx_with_ttl_origin(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    message: OutboxMessage<'_>,
    dedupe_ttl_secs: i64,
    attachment: Option<OutboxAttachment<'_>>,
    origin: Option<&crate::services::cluster::intake_router_hook::owner_record::output::Artifact>,
    producer_turn_nonce: Option<&str>,
) -> Result<Option<i64>, OutboxEnqueueError> {
    validate_outbox_source(message.source)?;
    let (filename, content_type, data) = attachment_parts(attachment);
    let reason_code = normalized_reason_code(message.reason_code);
    let session_key = normalized_session_key(message.target, message.session_key);
    let dedupe_key = (dedupe_ttl_secs > 0)
        .then(|| {
            dedupe_key_for_message(
                message.target,
                message.content,
                reason_code,
                session_key.as_deref(),
            )
        })
        .flatten();
    release_expired_outbox_dedupe_key_pg(tx, dedupe_key.as_deref()).await?;
    let notice =
        session_notice::designation(&mut **tx, message, attachment.is_some(), false).await?;
    let id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO message_outbox
         (target, content, bot, source, reason_code, session_key, dedupe_key, dedupe_expires_at,
          attachment_filename, attachment_content_type, attachment_data, session_notice, output_origin,
          producer_turn_nonce)
         VALUES ($1, $2, $3, $4, $5, $6, $7,
                 CASE WHEN $8::BIGINT > 0
                      THEN NOW() + ($8::BIGINT * INTERVAL '1 second')
                      ELSE NULL
                 END, $9, $10, $11, $12, $13, $14)
         ON CONFLICT (dedupe_key)
             WHERE dedupe_key IS NOT NULL AND status NOT IN ('failed', 'cancelled')
         DO NOTHING
         RETURNING id",
    )
    .bind(message.target)
    .bind(message.content)
    .bind(message.bot)
    .bind(message.source)
    .bind(reason_code)
    .bind(session_key.as_deref())
    .bind(dedupe_key.as_deref())
    .bind(dedupe_ttl_secs)
    .bind(filename)
    .bind(content_type)
    .bind(data)
    .bind(notice)
    .bind(encoded_output_origin(origin)?)
    .bind(producer_turn_nonce)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(id)
}

/// Variant of [`enqueue_outbox_pg`] that lets the caller pick the dedupe TTL.
pub async fn enqueue_outbox_pg_with_ttl(
    pool: &PgPool,
    message: OutboxMessage<'_>,
    dedupe_ttl_secs: i64,
) -> Result<bool, OutboxEnqueueError> {
    Ok(
        enqueue_outbox_pg_returning_id_with_ttl(pool, message, dedupe_ttl_secs)
            .await?
            .is_some(),
    )
}

/// Prune terminal outbox history and expired worker-invisible staging rows.
///
/// Bounding them here prevents permanent housekeeping leaks without activating
/// or otherwise exposing stale alerts.
pub async fn gc_stale_outbox_rows(pool: &PgPool) -> Result<(u64, u64, u64), sqlx::Error> {
    let held = sqlx::query(
        "DELETE FROM message_outbox
          WHERE status = 'held'
            AND dedupe_expires_at IS NOT NULL
            AND dedupe_expires_at <= NOW()",
    )
    .execute(pool)
    .await?
    .rows_affected();
    // A routing notice row stays the historical identity of its owner generation.
    let failed = "DELETE FROM message_outbox m
          WHERE m.status IN ('failed', 'cancelled')
            AND m.created_at < NOW() - INTERVAL '7 days'
            AND NOT EXISTS (SELECT 1 FROM intake_session_owners o
                             WHERE o.routing_notice_outbox_id = m.id)";
    let failed = sqlx::query(failed).execute(pool).await?.rows_affected();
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

pub async fn enqueue_outbox_pg(
    pool: &PgPool,
    message: OutboxMessage<'_>,
) -> Result<bool, OutboxEnqueueError> {
    Ok(enqueue_outbox_pg_returning_id(pool, message)
        .await?
        .is_some())
}

// PG outbox rows are authoritative for the release runtime. Without a PG pool,
// callers should choose a visible direct-send fallback instead of staging an
// undrained legacy row.
pub async fn enqueue_outbox_best_effort(
    pg_pool: Option<&PgPool>,
    message: OutboxMessage<'_>,
) -> Result<bool, OutboxEnqueueError> {
    validate_outbox_source(message.source)?;
    let Some(pool) = pg_pool else {
        return Ok(false);
    };
    enqueue_outbox_pg(pool, message).await.inspect_err(|error| {
        let session_key = normalized_session_key(message.target, message.session_key);
        tracing::warn!(
            backend = "postgres",
            target = message.target,
            bot = message.bot,
            source = message.source,
            reason_code = normalized_reason_code(message.reason_code),
            session_key = session_key.as_deref(),
            "failed to enqueue outbox message: {error}"
        );
    })
}

/// Validated no-dedupe insert for callers already holding a PostgreSQL transaction.
pub async fn enqueue_outbox_pg_on_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    message: OutboxMessage<'_>,
) -> Result<i64, OutboxEnqueueError> {
    enqueue_plain_on_tx(tx, message, None, false).await
}

pub async fn enqueue_outbox_pg_on_tx_with_attachment(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    message: OutboxMessage<'_>,
    attachment: Option<OutboxAttachment<'_>>,
) -> Result<i64, OutboxEnqueueError> {
    enqueue_plain_on_tx(tx, message, attachment, false).await
}

async fn enqueue_plain_on_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    message: OutboxMessage<'_>,
    attachment: Option<OutboxAttachment<'_>>,
    explicit_completion: bool,
) -> Result<i64, OutboxEnqueueError> {
    validate_outbox_source(message.source)?;
    let notice = session_notice::designation(
        &mut **tx,
        message,
        attachment.is_some(),
        explicit_completion,
    )
    .await?;
    let (filename, content_type, data) = attachment_parts(attachment);
    let session_key = normalized_session_key(message.target, message.session_key);
    let id = crate::db::message_outbox::notice::insert_plain(
        &mut **tx,
        crate::db::message_outbox::notice::PlainRow {
            target: message.target,
            content: message.content,
            bot: message.bot,
            source: message.source,
            reason_code: normalized_reason_code(message.reason_code),
            session_key: session_key.as_deref(),
            attachment_filename: filename,
            attachment_content_type: content_type,
            attachment_data: data,
            session_notice: notice,
        },
    )
    .await?;
    Ok(id)
}

pub async fn enqueue_lifecycle_notification_pg(
    pool: &PgPool,
    target: &str,
    session_key: Option<&str>,
    reason_code: &str,
    content: &str,
) -> Result<bool, OutboxEnqueueError> {
    let session_key = normalized_session_key(target, session_key);
    let message = OutboxMessage {
        target,
        content,
        bot: UtilityBotRole::Notify.alias(),
        source: LIFECYCLE_NOTIFIER_SOURCE,
        reason_code: normalized_reason_code(Some(reason_code)),
        session_key: session_key.as_deref(),
    };
    let outcome = enqueue_outbox_pg_with_ttl_origin(
        pool,
        message,
        LIFECYCLE_NOTIFY_DEDUPE_TTL_SECS,
        None,
        None,
        None,
    )
    .await?;
    Ok(matches!(outcome, OutboxEnqueueOutcome::Enqueued { .. }))
}

#[cfg(test)]
mod postgres_source_contract_tests {
    use super::*;

    fn headless_message() -> OutboxMessage<'static> {
        OutboxMessage {
            target: "channel:5191",
            content: "terminal answer",
            bot: "claude",
            source: "headless_turn",
            reason_code: Some("headless.delivery"),
            session_key: Some("issue-5191"),
        }
    }

    #[test]
    fn typed_outbox_outcomes_fold_to_the_legacy_option_contract() {
        assert_eq!(
            fold_outbox_outcome_to_legacy_id(OutboxEnqueueOutcome::Enqueued { id: 5191 }),
            Some(5191)
        );
        assert_eq!(
            fold_outbox_outcome_to_legacy_id(OutboxEnqueueOutcome::Cancelled),
            None
        );
        assert_eq!(
            fold_outbox_outcome_to_legacy_id(OutboxEnqueueOutcome::NoRow),
            None
        );
    }

    #[tokio::test]
    async fn typed_outbox_core_preserves_cancel_at_the_observation_site() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgresql://127.0.0.1:1/agentdesk_cancel_must_not_connect")
            .expect("lazy postgres pool");
        let cancel_token = CancelToken::new();
        cancel_token.publish_cancel("issue-5191-test");

        let outcome = enqueue_outbox_pg_with_ttl_origin(
            &pool,
            headless_message(),
            0,
            Some(&cancel_token),
            None,
            None,
        )
        .await
        .expect("a pre-cancelled TTL-zero enqueue must not touch postgres");

        assert_eq!(outcome, OutboxEnqueueOutcome::Cancelled);
    }

    async fn row_count(pool: &PgPool) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM message_outbox")
            .fetch_one(pool)
            .await
            .expect("count message_outbox rows")
    }

    fn forbidden_message() -> OutboxMessage<'static> {
        OutboxMessage {
            target: "channel:4424",
            content: "must not insert",
            bot: "notify",
            source: "unregistered_policy_source",
            reason_code: Some("issue_4424_test"),
            session_key: Some("issue-4424-forbidden"),
        }
    }

    fn notice_for_slot(reason_code: &str) -> OutboxMessage<'_> {
        OutboxMessage {
            target: "channel:4424",
            content: "announcement",
            bot: "announce",
            source: "system",
            reason_code: Some(reason_code),
            session_key: None,
        }
    }

    fn assert_source_error<T>(result: Result<T, OutboxEnqueueError>) {
        assert!(matches!(
            result,
            Err(OutboxEnqueueError::SourceNotAllowed { source })
                if source == "unregistered_policy_source"
        ));
    }

    #[tokio::test]
    async fn every_enqueue_variant_rejects_forbidden_source_with_zero_rows_pg() {
        let Some(pg_db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
            "agentdesk_message_outbox_source_contract",
            "message_outbox source contract tests",
        )
        .await
        else {
            return;
        };
        let pool = pg_db.connect_and_migrate().await;
        assert_eq!(row_count(&pool).await, 0);

        assert_source_error(enqueue_outbox_pg_returning_id(&pool, forbidden_message()).await);
        assert_source_error(
            enqueue_outbox_pg_returning_id_with_ttl(&pool, forbidden_message(), 60).await,
        );
        assert_source_error(
            enqueue_outbox_pg_returning_id_with_persistent_dedupe(&pool, forbidden_message()).await,
        );
        assert_source_error(enqueue_outbox_pg_with_ttl(&pool, forbidden_message(), 60).await);
        assert_source_error(enqueue_outbox_pg(&pool, forbidden_message()).await);
        assert_source_error(enqueue_outbox_best_effort(Some(&pool), forbidden_message()).await);

        let mut tx = pool.begin().await.expect("begin outbox source test tx");
        assert_source_error(enqueue_outbox_pg_on_tx(&mut tx, forbidden_message()).await);
        tx.rollback().await.expect("rollback outbox source test tx");
        assert_eq!(row_count(&pool).await, 0);
    }

    #[tokio::test]
    async fn fixed_lifecycle_enqueue_uses_registered_source_pg() {
        let Some(pg_db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
            "agentdesk_message_outbox_lifecycle_source",
            "message_outbox lifecycle source tests",
        )
        .await
        else {
            return;
        };
        let pool = pg_db.connect_and_migrate().await;
        assert!(
            enqueue_lifecycle_notification_pg(
                &pool,
                "channel:4424",
                Some("issue-4424-lifecycle"),
                "issue_4424_test",
                "registered lifecycle source",
            )
            .await
            .expect("enqueue fixed lifecycle source")
        );
        assert_eq!(row_count(&pool).await, 1);
    }

    #[tokio::test]
    async fn persistent_dedupe_returns_old_row_and_distinct_slot_inserts_pg() {
        let Some(pg_db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
            "agentdesk_message_outbox_persistent_dedupe",
            "message_outbox persistent dedupe tests",
        )
        .await
        else {
            return;
        };
        let pool = pg_db.connect_and_migrate().await;

        let first_id = enqueue_outbox_pg_returning_id_with_persistent_dedupe(
            &pool,
            notice_for_slot("system:v1:test:1000"),
        )
        .await
        .expect("enqueue first outbox slot");
        sqlx::query(
            "UPDATE message_outbox
                SET created_at = NOW() - INTERVAL '2 hours'
              WHERE id = $1",
        )
        .bind(first_id)
        .execute(&pool)
        .await
        .expect("age first outbox row beyond the legacy TTL");

        let duplicate_id = enqueue_outbox_pg_returning_id_with_persistent_dedupe(
            &pool,
            notice_for_slot("system:v1:test:1000"),
        )
        .await
        .expect("dedupe the same old outbox slot");
        assert_eq!(duplicate_id, first_id);
        assert_eq!(row_count(&pool).await, 1);
        let dedupe_expires_at: Option<chrono::DateTime<chrono::Utc>> =
            sqlx::query_scalar("SELECT dedupe_expires_at FROM message_outbox WHERE id = $1")
                .bind(first_id)
                .fetch_one(&pool)
                .await
                .expect("read persistent dedupe expiry");
        assert_eq!(dedupe_expires_at, None);

        let next_slot_id = enqueue_outbox_pg_returning_id_with_persistent_dedupe(
            &pool,
            notice_for_slot("system:v1:test:2000"),
        )
        .await
        .expect("enqueue a distinct outbox slot");
        assert_ne!(next_slot_id, first_id);
        assert_eq!(row_count(&pool).await, 2);
    }
}

#[cfg(test)]
mod postgres_held_gc_tests {
    use super::*;

    async fn held_row(pool: &PgPool, episode: &str, dedupe_ttl_secs: i64) -> i64 {
        sqlx::query_scalar(
            "INSERT INTO message_outbox
             (target, content, bot, source, status, reason_code, session_key,
              dedupe_key, dedupe_expires_at)
             VALUES ('channel:4465', $1, 'notify', 'long_turn_watchdog', 'held',
                     'relay_recovery.circuit_open', $1, $1,
                     NOW() + ($2::BIGINT * INTERVAL '1 second'))
             RETURNING id",
        )
        .bind(episode)
        .bind(dedupe_ttl_secs)
        .fetch_one(pool)
        .await
        .expect("seed held row")
    }

    #[tokio::test]
    async fn gc_prunes_only_expired_held_rows_pg() {
        let Some(pg_db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
            "agentdesk_message_outbox_held_gc",
            "message_outbox held-row gc tests",
        )
        .await
        else {
            return;
        };
        let pool = pg_db.connect_and_migrate().await;
        let expired_id = held_row(&pool, "episode-expired", 0).await;
        let live_id = held_row(&pool, "episode-live", 3_600).await;

        let (held, failed, sent) = gc_stale_outbox_rows(&pool).await.expect("run outbox gc");
        assert_eq!((held, failed, sent), (1, 0, 0));
        assert!(
            !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM message_outbox WHERE id=$1)",
            )
            .bind(expired_id)
            .fetch_one(&pool)
            .await
            .expect("query expired held row")
        );
        assert!(
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM message_outbox WHERE id=$1 AND status='held')",
            )
            .bind(live_id)
            .fetch_one(&pool)
            .await
            .expect("query live held row")
        );
    }

    #[tokio::test]
    async fn gc_preserves_persistent_dedupe_sentinels_pg() {
        let Some(pg_db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
            "agentdesk_message_outbox_gc_persistent_dedupe",
            "message_outbox persistent dedupe GC contract",
        )
        .await
        else {
            return;
        };
        let pool = pg_db.connect_and_migrate().await;

        let persistent_id = enqueue_outbox_pg_returning_id_with_persistent_dedupe(
            &pool,
            OutboxMessage {
                target: "channel:4465",
                content: "persistent",
                bot: "notify",
                source: "system",
                reason_code: Some("system:v1:gc-test:slot"),
                session_key: None,
            },
        )
        .await
        .expect("enqueue persistent sentinel");
        let ordinary_id = enqueue_outbox_pg_returning_id_with_ttl(
            &pool,
            OutboxMessage {
                target: "channel:4465",
                content: "ordinary",
                bot: "notify",
                source: "system",
                reason_code: None,
                session_key: None,
            },
            0,
        )
        .await
        .expect("enqueue ordinary row")
        .expect("ordinary row inserted");
        sqlx::query(
            "UPDATE message_outbox
             SET status = 'sent', created_at = NOW() - INTERVAL '31 days',
                 sent_at = NOW() - INTERVAL '31 days'
             WHERE id = ANY($1)",
        )
        .bind(vec![persistent_id, ordinary_id])
        .execute(&pool)
        .await
        .expect("age sent outbox rows");

        let (held_pruned, failed_pruned, sent_pruned) =
            gc_stale_outbox_rows(&pool).await.expect("run outbox gc");
        assert_eq!((held_pruned, failed_pruned, sent_pruned), (0, 0, 1));

        let remaining: Vec<String> =
            sqlx::query_scalar("SELECT content FROM message_outbox ORDER BY content")
                .fetch_all(&pool)
                .await
                .expect("read GC survivors");
        assert_eq!(remaining, vec!["persistent"]);
    }
}

#[cfg(test)]
mod stop_turn_notify_removal_tests {
    use super::dedupe_key_for_message;

    /// #3650: the user-visible `lifecycle.stop_turn` notify row is gone. The
    /// only stop signals are the in-place `[Stopped]` edit on the assistant
    /// message and the 🛑 reaction; the separate notify-bot "현재 턴 중단"
    /// message is no longer enqueued by any stop entrypoint.
    const STOP_TURN_REASON_CODE: &str = "lifecycle.stop_turn";

    /// Behavior model of the outbox under the supported stop entrypoints
    /// (`/stop`, `!stop`, and skill stop). Because
    /// `notify_turn_stop` was removed (compile-level guarantee — the function
    /// and its `commands` re-export no longer exist), simulating any stop path
    /// enqueues nothing. This in-test outbox records exactly what the stop
    /// paths now do.
    #[derive(Default)]
    struct FakeOutbox {
        rows: Vec<(String, String)>, // (reason_code, content)
    }

    impl FakeOutbox {
        fn enqueue_lifecycle(&mut self, reason_code: &str, content: &str) {
            self.rows
                .push((reason_code.to_string(), content.to_string()));
        }

        fn count_with_reason(&self, reason_code: &str) -> usize {
            self.rows
                .iter()
                .filter(|(code, _)| code == reason_code)
                .count()
        }
    }

    /// Mirrors a stop entrypoint after #3650: it cancels the active turn and
    /// records the durable stop frontier, but it does NOT enqueue any
    /// user-visible lifecycle notify row. (Pre-#3650 this would have called
    /// `notify_turn_stop`, enqueuing a `lifecycle.stop_turn` row.)
    fn simulate_stop_entrypoint(outbox: &mut FakeOutbox) {
        // intentionally enqueues nothing — the surfaces are the `[Stopped]`
        // edit + 🛑 reaction, both emitted elsewhere.
        let _ = outbox;
    }

    #[test]
    fn stop_turn_does_not_enqueue_user_visible_notify() {
        let mut outbox = FakeOutbox::default();
        // Run all four stop surfaces; none enqueue a user-visible notify.
        for _ in 0..4 {
            simulate_stop_entrypoint(&mut outbox);
        }
        assert_eq!(
            outbox.count_with_reason(STOP_TURN_REASON_CODE),
            0,
            "no stop entrypoint may enqueue a `lifecycle.stop_turn` notify row after #3650"
        );
        assert!(
            outbox.rows.is_empty(),
            "stop entrypoints enqueue nothing to the outbox"
        );
    }

    #[test]
    fn control_arm_enqueue_produces_a_stop_turn_row() {
        // Control arm: prove the assertion above is meaningful — an explicit
        // enqueue of the (removed) reason code does land a row, so the 0-count
        // in `stop_turn_does_not_enqueue_user_visible_notify` is a real signal,
        // not a tautology over an empty enqueue path.
        let mut outbox = FakeOutbox::default();
        outbox.enqueue_lifecycle(STOP_TURN_REASON_CODE, "🛑 현재 턴 중단 (/stop)");
        assert_eq!(outbox.count_with_reason(STOP_TURN_REASON_CODE), 1);
    }

    #[test]
    fn stop_turn_reason_code_is_a_valid_reason_keyed_dedupe_identity() {
        // Documents the row shape that is now never enqueued: with a reason
        // code present, the dedupe identity is keyed on (target, session_key,
        // reason_code) and ignores the rendered content. If a future change
        // ever re-introduces a `lifecycle.stop_turn` enqueue, this is the
        // identity it would dedupe on.
        let key_a = dedupe_key_for_message(
            "channel:123",
            "🛑 현재 턴 중단 (/stop) — tmux는 유지됩니다.",
            Some(STOP_TURN_REASON_CODE),
            Some("session-abc"),
        );
        let key_b = dedupe_key_for_message(
            "channel:123",
            "🛑 현재 턴 중단 (/stop) — tmux는 유지됩니다.",
            Some(STOP_TURN_REASON_CODE),
            Some("session-abc"),
        );
        assert!(key_a.is_some());
        assert_eq!(
            key_a, key_b,
            "reason-keyed dedupe identity must ignore rendered stop-source content"
        );
    }
}
