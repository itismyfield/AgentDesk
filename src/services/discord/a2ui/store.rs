use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgExecutor, PgPool, types::Json};

use crate::services::tui_o::shadow::UnitKey;

pub struct CardKey<'a> {
    pub unit: &'a UnitKey,
    pub block_index: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum CardStatus {
    Claimed,
    Posted,
    Failed,
    FallbackPending,
}

#[derive(Debug, PartialEq, sqlx::FromRow)]
pub struct CardRow {
    pub status: CardStatus,
    pub card_message_id: Option<String>,
    pub snapshot: Value,
    pub revision: i64,
    pub original_json: String,
    pub original_fence: String,
    pub created_at: DateTime<Utc>,
}

/// Returns true for the caller that inserts the initial row.
pub async fn claim<'e>(
    executor: impl PgExecutor<'e>,
    key: &CardKey<'_>,
    surface_id: &str,
    snapshot: &Value,
    original_json: &str,
    original_fence: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "INSERT INTO discord_a2ui_cards
            (unit_key, block_index, surface_id, snapshot, original_json, original_fence)
         SELECT $1, $2, $3, $4, $5, $6
         FROM a2ui_unit_projection WHERE unit_key = $1 AND decision = 'hide_v1'
         ON CONFLICT DO NOTHING",
    )
    .bind(Json(key.unit))
    .bind(key.block_index)
    .bind(surface_id)
    .bind(snapshot)
    .bind(original_json)
    .bind(original_fence)
    .execute(executor)
    .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn load(pool: &PgPool, key: &CardKey<'_>) -> Result<Option<CardRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT status, card_message_id, snapshot, revision, original_json, original_fence, created_at
         FROM discord_a2ui_cards
         WHERE unit_key = $1 AND block_index = $2",
    )
    .bind(Json(key.unit))
    .bind(key.block_index)
    .fetch_optional(pool)
    .await
}

/// Updates the snapshot and lifecycle fields together, returning the new revision on success.
pub async fn compare_and_swap(
    pool: &PgPool,
    key: &CardKey<'_>,
    expected_revision: i64,
    status: CardStatus,
    card_message_id: Option<&str>,
    snapshot: &Value,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE discord_a2ui_cards
         SET revision = revision + 1, status = $4, card_message_id = $5, snapshot = $6
         WHERE unit_key = $1 AND block_index = $2
           AND revision = $3 AND $4 <> 'fallback_pending'
           AND (status = 'claimed'
                OR (status = 'posted' AND $4 = 'posted' AND card_message_id = $5))
         RETURNING revision",
    )
    .bind(Json(key.unit))
    .bind(key.block_index)
    .bind(expected_revision)
    .bind(status)
    .bind(card_message_id)
    .bind(snapshot)
    .fetch_optional(pool)
    .await
}
