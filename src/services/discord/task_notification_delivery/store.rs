//! PostgreSQL-backed task-card state and lease authority (#4055).

mod card_claim;
mod inline_claim;
pub(super) mod monitor;
pub(super) use inline_claim::claim_event;
mod retired_metadata;
pub(super) use retired_metadata::claim_retired_metadata;
mod retention;
mod terminal_footer;

use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row};

use super::{TaskCardScope, stable_nonce};

#[cfg(test)]
pub(super) use card_claim::install_new_terminal_claim_race_hook;
use card_claim::{claim_card_pg, find_terminal_delivery_pg};
use retention::cleanup_old_rows_pg;
#[cfg(test)]
pub(super) use retention::cleanup_old_rows_pg_checked;

use terminal_footer::record_footer_only_pg;

const LEASE_SECONDS: i64 = 30;
pub(super) const RETENTION_DAYS: i64 = 7;
const RETENTION_DELETE_LIMIT: i64 = 64;

fn required_store(pool: Option<&PgPool>) -> Result<&PgPool, String> {
    pool.ok_or_else(|| {
        "task card PostgreSQL authority is unavailable without a database pool".to_string()
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClaimAction {
    Post,
    Edit { message_id: u64 },
}

#[derive(Clone, Debug)]
pub(super) struct ClaimedCard {
    pub(super) scope: TaskCardScope,
    pub(super) lease_owner: String,
    pub(super) bot_key: String,
    pub(super) discord_nonce: String,
    pub(super) revision: i32,
    pub(super) update_count: u64,
    pub(super) rendered_content: String,
    pub(super) action: ClaimAction,
    pub(super) new_terminal_completion: bool,
    pub(super) monitor: Option<monitor::Observation>,
    pub(super) post_started: bool,
}

#[derive(Clone, Debug)]
pub(super) enum CardClaim {
    Existing { message_id: u64, bot_key: String },
    Owned(Box<ClaimedCard>),
    Busy { bot_key: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CardPostAttempt {
    pub(super) started_at: DateTime<Utc>,
    pub(super) resumed: bool,
}

pub(super) async fn record_footer_only(
    pool: Option<&PgPool>,
    scope: &TaskCardScope,
    content: &str,
    content_hash: &str,
) -> Result<(), String> {
    record_footer_only_pg(required_store(pool)?, scope, content, content_hash).await
}

pub(super) async fn claim_card(
    pool: Option<&PgPool>,
    scope: &TaskCardScope,
    preferred_bot_key: &str,
    seed_content: &str,
    seed_hash: &str,
) -> Result<CardClaim, String> {
    claim_card_pg(
        required_store(pool)?,
        scope,
        preferred_bot_key,
        seed_content,
        seed_hash,
    )
    .await
}

pub(super) async fn mark_posted(
    pool: Option<&PgPool>,
    claimed: &ClaimedCard,
    message_id: u64,
    content: &str,
    content_hash: &str,
) -> Result<(), String> {
    mark_posted_pg(
        required_store(pool)?,
        claimed,
        message_id,
        content,
        content_hash,
    )
    .await
}

pub(super) async fn begin_card_post(
    pool: Option<&PgPool>,
    claimed: &ClaimedCard,
) -> Result<CardPostAttempt, String> {
    begin_card_post_pg(required_store(pool)?, claimed).await
}

pub(super) async fn mark_edited(
    pool: Option<&PgPool>,
    claimed: &ClaimedCard,
    message_id: u64,
    content: &str,
    content_hash: &str,
) -> Result<(), String> {
    mark_edited_pg(
        required_store(pool)?,
        claimed,
        message_id,
        content,
        content_hash,
    )
    .await
}

pub(super) async fn mark_post_failure(
    pool: Option<&PgPool>,
    claimed: &ClaimedCard,
    error: &str,
) -> Result<(), String> {
    mark_failure_pg(required_store(pool)?, claimed, None, "posting", error).await
}

pub(super) async fn mark_edit_failure(
    pool: Option<&PgPool>,
    claimed: &ClaimedCard,
    message_id: u64,
    error: &str,
) -> Result<(), String> {
    mark_failure_pg(
        required_store(pool)?,
        claimed,
        Some(message_id),
        "card_posted",
        error,
    )
    .await
}

pub(super) async fn prepare_replacement(
    pool: Option<&PgPool>,
    claimed: &ClaimedCard,
    missing_message_id: u64,
    content: &str,
    content_hash: &str,
) -> Result<ClaimedCard, String> {
    let mut replacement = prepare_replacement_pg(
        required_store(pool)?,
        claimed,
        missing_message_id,
        content,
        content_hash,
    )
    .await?;
    replacement.monitor = claimed.monitor.clone();
    replacement.update_count = claimed.update_count;
    replacement.scope.terminal_delivery_fingerprint =
        claimed.scope.terminal_delivery_fingerprint.clone();
    Ok(replacement)
}

fn claimed_from_row(
    scope: &TaskCardScope,
    lease_owner: String,
    row: &sqlx::postgres::PgRow,
    action: ClaimAction,
) -> Result<ClaimedCard, String> {
    let update_count: i64 = row.get("update_count");
    Ok(ClaimedCard {
        scope: scope.clone(),
        lease_owner,
        bot_key: row.get("bot_key"),
        discord_nonce: row.get("discord_nonce"),
        revision: row.get("revision"),
        update_count: u64::try_from(update_count)
            .map_err(|_| format!("invalid task card update_count {update_count}"))?,
        rendered_content: row.get("rendered_content"),
        action,
        new_terminal_completion: false,
        monitor: None,
        post_started: row
            .get::<Option<DateTime<Utc>>, _>("post_started_at")
            .is_some(),
    })
}

async fn begin_card_post_pg(
    pool: &PgPool,
    claimed: &ClaimedCard,
) -> Result<CardPostAttempt, String> {
    let existing: Option<DateTime<Utc>> = sqlx::query_scalar(
        "SELECT post_started_at FROM task_notification_card_state
         WHERE channel_id = $1 AND provider = $2 AND session_key = $3 AND event_key = $4
           AND lease_owner = $5 AND delivery_state = 'posting'",
    )
    .bind(db_id(claimed.scope.channel_id, "channel_id")?)
    .bind(&claimed.scope.provider)
    .bind(&claimed.scope.session_key)
    .bind(&claimed.scope.event_key)
    .bind(&claimed.lease_owner)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("load task card POST boundary: {error}"))?
    .ok_or_else(|| "task card POST boundary lost exact lease ownership".to_string())?;
    if let Some(started_at) = existing {
        return Ok(CardPostAttempt {
            started_at,
            resumed: true,
        });
    }
    let started_at: DateTime<Utc> = sqlx::query_scalar(
        "UPDATE task_notification_card_state
         SET post_started_at = NOW(), updated_at = NOW()
         WHERE channel_id = $1 AND provider = $2 AND session_key = $3 AND event_key = $4
           AND lease_owner = $5 AND delivery_state = 'posting'
           AND post_started_at IS NULL
         RETURNING post_started_at",
    )
    .bind(db_id(claimed.scope.channel_id, "channel_id")?)
    .bind(&claimed.scope.provider)
    .bind(&claimed.scope.session_key)
    .bind(&claimed.scope.event_key)
    .bind(&claimed.lease_owner)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("persist task card POST boundary: {error}"))?
    .ok_or_else(|| "task card POST boundary CAS changed zero rows".to_string())?;
    Ok(CardPostAttempt {
        started_at,
        resumed: false,
    })
}

async fn mark_posted_pg(
    pool: &PgPool,
    claimed: &ClaimedCard,
    message_id: u64,
    content: &str,
    content_hash: &str,
) -> Result<(), String> {
    let mut transaction = pool
        .begin()
        .await
        .map_err(|error| format!("begin posted task card commit: {error}"))?;
    let changed = sqlx::query(
        "UPDATE task_notification_card_state
         SET surface_owner = 'card', delivery_state = 'card_posted',
             discord_message_id = $6, rendered_content = $7, content_hash = $8,
             lease_owner = NULL, lease_expires_at = NULL, last_error = NULL,
             post_started_at = NULL,
             updated_at = NOW()
         WHERE channel_id = $1 AND provider = $2 AND session_key = $3 AND event_key = $4
           AND lease_owner = $5 AND delivery_state = 'posting'",
    )
    .bind(db_id(claimed.scope.channel_id, "channel_id")?)
    .bind(&claimed.scope.provider)
    .bind(&claimed.scope.session_key)
    .bind(&claimed.scope.event_key)
    .bind(&claimed.lease_owner)
    .bind(db_id(message_id, "message_id")?)
    .bind(content)
    .bind(content_hash)
    .execute(&mut *transaction)
    .await
    .map_err(|error| format!("commit posted task card: {error}"))?
    .rows_affected();
    exact_change(changed, "commit posted task card")?;
    if claimed.monitor.is_some() {
        sqlx::query("UPDATE task_notification_card_state SET update_count=$2, terminal_delivery_fingerprint=$3 WHERE channel_id=$1 AND provider=$4 AND session_key=$5 AND event_key=$6")
            .bind(claimed.scope.channel_id as i64).bind(claimed.update_count as i64).bind(&claimed.scope.terminal_delivery_fingerprint)
            .bind(&claimed.scope.provider).bind(&claimed.scope.session_key).bind(&claimed.scope.event_key)
            .execute(&mut *transaction).await.map_err(|e|e.to_string())?;
    }
    let journal = if claimed.scope.terminal_delivery_fingerprint.is_some() {
        sqlx::query(
            "INSERT INTO task_notification_terminal_delivery
                 (channel_id, provider, session_key, event_key,
                  terminal_delivery_fingerprint, discord_message_id, bot_key, content_hash)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (channel_id, provider, terminal_delivery_fingerprint)
                 WHERE terminal_delivery_fingerprint IS NOT NULL
             DO UPDATE SET
                 session_key = EXCLUDED.session_key,
                 event_key = EXCLUDED.event_key,
                 discord_message_id = EXCLUDED.discord_message_id,
                 bot_key = EXCLUDED.bot_key,
                 content_hash = EXCLUDED.content_hash,
                 delivered_at = NOW()",
        )
        .bind(db_id(claimed.scope.channel_id, "channel_id")?)
        .bind(&claimed.scope.provider)
        .bind(&claimed.scope.session_key)
        .bind(&claimed.scope.event_key)
        .bind(&claimed.scope.terminal_delivery_fingerprint)
        .bind(db_id(message_id, "message_id")?)
        .bind(&claimed.bot_key)
        .bind(content_hash)
        .execute(&mut *transaction)
        .await
    } else {
        sqlx::query(
            "INSERT INTO task_notification_terminal_delivery
                 (channel_id, provider, session_key, event_key,
                  terminal_delivery_fingerprint, discord_message_id, bot_key, content_hash)
             VALUES ($1, $2, $3, $4, NULL, $5, $6, $7)
             ON CONFLICT (channel_id, provider, session_key, event_key, discord_message_id)
             DO UPDATE SET
                 bot_key = EXCLUDED.bot_key,
                 content_hash = EXCLUDED.content_hash,
                 delivered_at = NOW()",
        )
        .bind(db_id(claimed.scope.channel_id, "channel_id")?)
        .bind(&claimed.scope.provider)
        .bind(&claimed.scope.session_key)
        .bind(&claimed.scope.event_key)
        .bind(db_id(message_id, "message_id")?)
        .bind(&claimed.bot_key)
        .bind(content_hash)
        .execute(&mut *transaction)
        .await
    };
    journal.map_err(|error| format!("journal terminal card delivery: {error}"))?;
    monitor::record(&mut transaction, claimed, message_id)
        .await
        .map_err(|e| e.to_string())?;
    transaction
        .commit()
        .await
        .map_err(|error| format!("commit posted task card transaction: {error}"))?;
    cleanup_old_rows_pg(pool).await;
    Ok(())
}

async fn mark_edited_pg(
    pool: &PgPool,
    claimed: &ClaimedCard,
    message_id: u64,
    content: &str,
    content_hash: &str,
) -> Result<(), String> {
    if claimed.monitor.is_some() {
        return monitor::mark_edited(pool, claimed, message_id, content, content_hash).await;
    }
    let changed = sqlx::query(
        "UPDATE task_notification_card_state
         SET rendered_content = $7, content_hash = $8,
             lease_owner = NULL, lease_expires_at = NULL, last_error = NULL,
             updated_at = NOW()
         WHERE channel_id = $1 AND provider = $2 AND session_key = $3 AND event_key = $4
           AND lease_owner = $5 AND delivery_state = 'card_posted'
           AND discord_message_id = $6",
    )
    .bind(db_id(claimed.scope.channel_id, "channel_id")?)
    .bind(&claimed.scope.provider)
    .bind(&claimed.scope.session_key)
    .bind(&claimed.scope.event_key)
    .bind(&claimed.lease_owner)
    .bind(db_id(message_id, "message_id")?)
    .bind(content)
    .bind(content_hash)
    .execute(pool)
    .await
    .map_err(|error| format!("commit edited task card: {error}"))?
    .rows_affected();
    exact_change(changed, "commit edited task card")
}

async fn mark_failure_pg(
    pool: &PgPool,
    claimed: &ClaimedCard,
    message_id: Option<u64>,
    expected_state: &str,
    error: &str,
) -> Result<(), String> {
    let message_id = message_id.map(|id| db_id(id, "message_id")).transpose()?;
    let changed = sqlx::query(
        "UPDATE task_notification_card_state
         SET lease_owner = NULL, lease_expires_at = NULL, last_error = $7,
             updated_at = NOW()
         WHERE channel_id = $1 AND provider = $2 AND session_key = $3 AND event_key = $4
           AND lease_owner = $5 AND delivery_state = $6
           AND ($8::BIGINT IS NULL OR discord_message_id = $8)",
    )
    .bind(db_id(claimed.scope.channel_id, "channel_id")?)
    .bind(&claimed.scope.provider)
    .bind(&claimed.scope.session_key)
    .bind(&claimed.scope.event_key)
    .bind(&claimed.lease_owner)
    .bind(expected_state)
    .bind(error)
    .bind(message_id)
    .execute(pool)
    .await
    .map_err(|db_error| format!("record task card transport failure: {db_error}"))?
    .rows_affected();
    exact_change(changed, "record task card transport failure")
}

async fn prepare_replacement_pg(
    pool: &PgPool,
    claimed: &ClaimedCard,
    missing_message_id: u64,
    content: &str,
    content_hash: &str,
) -> Result<ClaimedCard, String> {
    let next_revision = claimed.revision.saturating_add(1);
    let next_nonce = stable_nonce(&claimed.scope, next_revision);
    let row = sqlx::query(
        "UPDATE task_notification_card_state
         SET delivery_state = 'posting', discord_message_id = NULL,
             revision = $7, discord_nonce = $8,
             lease_expires_at = NOW() + make_interval(secs => $9),
             rendered_content = $10, content_hash = $11,
             post_started_at = NULL, last_error = NULL, updated_at = NOW()
         WHERE channel_id = $1 AND provider = $2 AND session_key = $3 AND event_key = $4
           AND lease_owner = $5 AND delivery_state = 'card_posted'
           AND discord_message_id = $6
         RETURNING bot_key, discord_nonce, revision, update_count, rendered_content, post_started_at",
    )
    .bind(db_id(claimed.scope.channel_id, "channel_id")?)
    .bind(&claimed.scope.provider)
    .bind(&claimed.scope.session_key)
    .bind(&claimed.scope.event_key)
    .bind(&claimed.lease_owner)
    .bind(db_id(missing_message_id, "message_id")?)
    .bind(next_revision)
    .bind(next_nonce)
    .bind(LEASE_SECONDS)
    .bind(content)
    .bind(content_hash)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("prepare missing task card replacement: {error}"))?
    .ok_or_else(|| "task card replacement lost its exact message/lease ownership".to_string())?;
    claimed_from_row(
        &claimed.scope,
        claimed.lease_owner.clone(),
        &row,
        ClaimAction::Post,
    )
}

fn db_id(id: u64, field: &str) -> Result<i64, String> {
    i64::try_from(id).map_err(|_| format!("{field} {id} exceeds PostgreSQL BIGINT"))
}

fn message_id(value: Option<i64>) -> Result<u64, String> {
    let value = value.ok_or_else(|| "card_posted row omitted discord_message_id".to_string())?;
    u64::try_from(value).map_err(|_| format!("invalid Discord message id {value}"))
}

fn exact_change(changed: u64, action: &str) -> Result<(), String> {
    (changed == 1)
        .then_some(())
        .ok_or_else(|| format!("{action} changed {changed} rows; exact lease ownership was lost"))
}
