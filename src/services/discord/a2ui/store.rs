use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgPool;

pub struct CardKey<'a> {
    pub channel_id: u64,
    pub source_message_key: &'a str,
    pub surface_id: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum CardStatus {
    Claimed,
    Posted,
    Failed,
}

#[derive(Debug, PartialEq, sqlx::FromRow)]
pub struct CardRow {
    pub status: CardStatus,
    pub card_message_id: Option<String>,
    pub snapshot: Value,
    pub revision: i64,
    pub original_json: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// Returns true for the caller that inserts the initial row.
pub async fn claim(
    pool: &PgPool,
    key: &CardKey<'_>,
    snapshot: &Value,
    original_json: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "INSERT INTO discord_a2ui_cards
            (channel_id, source_message_key, surface_id, snapshot, original_json)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (channel_id, source_message_key, surface_id) DO NOTHING",
    )
    .bind(key.channel_id.to_string())
    .bind(key.source_message_key)
    .bind(key.surface_id)
    .bind(snapshot)
    .bind(original_json)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn load(pool: &PgPool, key: &CardKey<'_>) -> Result<Option<CardRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT status, card_message_id, snapshot, revision, original_json, created_at
         FROM discord_a2ui_cards
         WHERE channel_id = $1 AND source_message_key = $2 AND surface_id = $3",
    )
    .bind(key.channel_id.to_string())
    .bind(key.source_message_key)
    .bind(key.surface_id)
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
         SET revision = revision + 1, status = $5, card_message_id = $6, snapshot = $7
         WHERE channel_id = $1 AND source_message_key = $2 AND surface_id = $3
           AND revision = $4
           AND (status = 'claimed'
                OR (status = 'posted' AND $5 = 'posted' AND card_message_id = $6))
         RETURNING revision",
    )
    .bind(key.channel_id.to_string())
    .bind(key.source_message_key)
    .bind(key.surface_id)
    .bind(expected_revision)
    .bind(status)
    .bind(card_message_id)
    .bind(snapshot)
    .fetch_optional(pool)
    .await
}
