mod card_claim;
mod inline_claim;
pub(super) mod monitor;
pub(super) use inline_claim::claim_event;
mod retention;
mod terminal_footer;

#[cfg(test)]
pub(super) mod tests {
    pub(in crate::services::chat::cards) use super::card_claim::tests::install_new_terminal_claim_race_hook;
    pub(in crate::services::chat::cards) use super::retention::tests::cleanup_old_rows_pg_checked;
}

use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row};

use super::{TaskCardScope, stable_nonce};

pub(super) use card_claim::claim_card_pg;
use card_claim::find_terminal_delivery_pg;
use retention::cleanup_old_rows_pg;

use terminal_footer::record_footer_only_pg;

const LEASE_SECONDS: i64 = 30;
pub(super) const RETENTION_DAYS: i64 = 7;
const RETENTION_DELETE_LIMIT: i64 = 64;

pub(super) fn required_store(pool: Option<&PgPool>) -> Result<&PgPool, String> {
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

pub(super) async fn begin_card_post(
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

pub(super) const UPSERT_BY_FINGERPRINT: &str = "INSERT INTO task_notification_terminal_delivery (channel_id, provider, session_key, event_key, terminal_delivery_fingerprint, discord_message_id, bot_key, content_hash) VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT (channel_id, provider, terminal_delivery_fingerprint) WHERE terminal_delivery_fingerprint IS NOT NULL DO UPDATE SET session_key = EXCLUDED.session_key, event_key = EXCLUDED.event_key, discord_message_id = EXCLUDED.discord_message_id, bot_key = EXCLUDED.bot_key, content_hash = EXCLUDED.content_hash, delivered_at = NOW()";
pub(super) const UPSERT_BY_MESSAGE_DELIVERED: &str = "INSERT INTO task_notification_terminal_delivery (channel_id, provider, session_key, event_key, terminal_delivery_fingerprint, discord_message_id, bot_key, content_hash) VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT (channel_id, provider, session_key, event_key, discord_message_id) DO UPDATE SET bot_key = EXCLUDED.bot_key, content_hash = EXCLUDED.content_hash, delivered_at = NOW()";
pub(super) const UPSERT_PRESERVE_HASH: &str = "INSERT INTO task_notification_terminal_delivery (channel_id, provider, session_key, event_key, terminal_delivery_fingerprint, discord_message_id, bot_key, content_hash) VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT (channel_id, provider, session_key, event_key, discord_message_id) DO UPDATE SET terminal_delivery_fingerprint = COALESCE(task_notification_terminal_delivery.terminal_delivery_fingerprint, EXCLUDED.terminal_delivery_fingerprint), bot_key = EXCLUDED.bot_key, content_hash = task_notification_terminal_delivery.content_hash";
pub(super) const UPSERT_OVERWRITE_HASH: &str = "INSERT INTO task_notification_terminal_delivery (channel_id, provider, session_key, event_key, terminal_delivery_fingerprint, discord_message_id, bot_key, content_hash) VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT (channel_id, provider, session_key, event_key, discord_message_id) DO UPDATE SET terminal_delivery_fingerprint = COALESCE(task_notification_terminal_delivery.terminal_delivery_fingerprint, EXCLUDED.terminal_delivery_fingerprint), bot_key = EXCLUDED.bot_key, content_hash = EXCLUDED.content_hash";

pub(super) async fn upsert_terminal_delivery<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    (channel_id, provider, session_key, event_key): (i64, &str, &str, &str),
    (fingerprint, message_id, bot_key, content_hash): (Option<&str>, Option<i64>, &str, &str),
    sql: &'static str,
    label: &str,
) -> Result<(), String> {
    sqlx::query(sql)
        .bind(channel_id)
        .bind(provider)
        .bind(session_key)
        .bind(event_key)
        .bind(fingerprint)
        .bind(message_id)
        .bind(bot_key)
        .bind(content_hash)
        .execute(executor)
        .await
        .map_err(|error| format!("{label}: {error}"))
        .map(drop)
}

async fn commit_card_state<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    claimed: &ClaimedCard,
    (channel_id, msg_id): (i64, i64),
    (content, content_hash): (&str, &str),
    posted: bool,
) -> Result<(), String> {
    let is_monitor = claimed.monitor.is_some();
    let sql = if posted {
        "UPDATE task_notification_card_state SET surface_owner = 'card', delivery_state = 'card_posted', discord_message_id = $6, post_started_at = NULL, rendered_content = $7, content_hash = $8, update_count = CASE WHEN $9 THEN $10 ELSE update_count END, terminal_delivery_fingerprint = CASE WHEN $9 THEN $11 ELSE terminal_delivery_fingerprint END, lease_owner = NULL, lease_expires_at = NULL, last_error = NULL, updated_at = NOW() WHERE channel_id = $1 AND provider = $2 AND session_key = $3 AND event_key = $4 AND lease_owner = $5 AND delivery_state = 'posting'"
    } else {
        "UPDATE task_notification_card_state SET rendered_content = $7, content_hash = $8, update_count = CASE WHEN $9 THEN $10 ELSE update_count END, terminal_delivery_fingerprint = CASE WHEN $9 THEN $11 ELSE terminal_delivery_fingerprint END, lease_owner = NULL, lease_expires_at = NULL, last_error = NULL, updated_at = NOW() WHERE channel_id = $1 AND provider = $2 AND session_key = $3 AND event_key = $4 AND lease_owner = $5 AND delivery_state = 'card_posted' AND discord_message_id = $6"
    };
    let action = if posted {
        "commit posted task card"
    } else if is_monitor {
        "commit Monitor edit"
    } else {
        "commit edited task card"
    };
    let changed = sqlx::query(sql)
        .bind(channel_id)
        .bind(&claimed.scope.provider)
        .bind(&claimed.scope.session_key)
        .bind(&claimed.scope.event_key)
        .bind(&claimed.lease_owner)
        .bind(msg_id)
        .bind(content)
        .bind(content_hash)
        .bind(is_monitor)
        .bind(claimed.update_count as i64)
        .bind(&claimed.scope.terminal_delivery_fingerprint)
        .execute(executor)
        .await
        .map_err(|error| format!("{action}: {error}"))?
        .rows_affected();
    exact_change(changed, action)
}

pub(super) async fn mark_posted(
    pool: &PgPool,
    claimed: &ClaimedCard,
    message_id: u64,
    content: &str,
    content_hash: &str,
) -> Result<(), String> {
    let ids = (
        db_id(claimed.scope.channel_id, "channel_id")?,
        db_id(message_id, "message_id")?,
    );
    let mut transaction = pool
        .begin()
        .await
        .map_err(|error| format!("begin posted task card commit: {error}"))?;
    commit_card_state(
        &mut *transaction,
        claimed,
        ids,
        (content, content_hash),
        true,
    )
    .await?;
    let conflict = if claimed.scope.terminal_delivery_fingerprint.is_some() {
        UPSERT_BY_FINGERPRINT
    } else {
        UPSERT_BY_MESSAGE_DELIVERED
    };
    let scope = &claimed.scope;
    upsert_terminal_delivery(
        &mut *transaction,
        (ids.0, &scope.provider, &scope.session_key, &scope.event_key),
        (
            scope.terminal_delivery_fingerprint.as_deref(),
            Some(ids.1),
            &claimed.bot_key,
            content_hash,
        ),
        conflict,
        "journal terminal card delivery",
    )
    .await?;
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

pub(super) async fn mark_edited(
    pool: &PgPool,
    claimed: &ClaimedCard,
    message_id: u64,
    content: &str,
    content_hash: &str,
) -> Result<(), String> {
    let ids = (
        db_id(claimed.scope.channel_id, "channel_id")?,
        db_id(message_id, "message_id")?,
    );
    if claimed.monitor.is_none() {
        return commit_card_state(pool, claimed, ids, (content, content_hash), false).await;
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    commit_card_state(&mut *tx, claimed, ids, (content, content_hash), false).await?;
    monitor::record(&mut tx, claimed, message_id)
        .await
        .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())
}

pub(super) async fn mark_failure(
    pool: &PgPool,
    claimed: &ClaimedCard,
    error: &str,
) -> Result<(), String> {
    let (expected_state, message_id) = match claimed.action {
        ClaimAction::Post => ("posting", None),
        ClaimAction::Edit { message_id } => ("card_posted", Some(db_id(message_id, "message_id")?)),
    };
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

pub(super) async fn prepare_replacement(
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
    let mut replacement = claimed_from_row(
        &claimed.scope,
        claimed.lease_owner.clone(),
        &row,
        ClaimAction::Post,
    )?;
    replacement.monitor = claimed.monitor.clone();
    replacement.update_count = claimed.update_count;
    Ok(replacement)
}

pub(super) async fn posted_part(
    pool: &PgPool,
    scope: &TaskCardScope,
) -> Result<Option<(String, u64)>, String> {
    let row = sqlx::query(
        "SELECT bot_key, discord_message_id FROM task_notification_card_state
          WHERE channel_id=$1 AND provider=$2 AND session_key=$3 AND event_key=$4
          AND delivery_state='card_posted'",
    )
    .bind(db_id(scope.channel_id, "channel_id")?)
    .bind(&scope.provider)
    .bind(&scope.session_key)
    .bind(&scope.event_key)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())?;
    row.map(|row| {
        Ok((
            row.get("bot_key"),
            message_id(row.get("discord_message_id"))?,
        ))
    })
    .transpose()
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
