use adk_runtime::services::tui_o::shadow::{PieceDigest, UnitKey};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgPool, types::Json};

use super::{
    DetectedReply,
    projection::{HiddenProjection, Projection, record_projection},
};

pub struct CardKey<'a> {
    pub unit: &'a UnitKey,
    pub block_index: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum CardStatus {
    AwaitBody,
    Claimed,
    Posted,
    FallbackPending,
}

#[derive(Debug, PartialEq, sqlx::FromRow)]
pub struct CardRow {
    pub status: CardStatus,
    pub body_message_id: Option<String>,
    pub card_message_id: Option<String>,
    pub snapshot: Value,
    pub revision: i64,
    pub original_json: String,
    pub original_fence: String,
    pub created_at: DateTime<Utc>,
}

/// Commits the hide decision and its original blocks together.
pub async fn capture_unit(
    pool: &PgPool,
    unit: &UnitKey,
    reply: &DetectedReply<'_>,
    split_version: u32,
    piece_digests: Vec<PieceDigest>,
) -> Result<bool, sqlx::Error> {
    let removed_ranges = reply
        .blocks()
        .iter()
        .map(|block| block.fence_range.clone())
        .collect();
    let hide = HiddenProjection::new(reply.body, removed_ranges, split_version, piece_digests)
        .ok_or_else(|| {
            sqlx::Error::Protocol("capture requires a valid hidden projection".into())
        })?;
    let mut tx = pool.begin().await?;
    if !record_projection(&mut *tx, unit, &Projection::HideV1(hide)).await? {
        tx.rollback().await?;
        return Ok(false);
    }
    for block in reply.blocks() {
        sqlx::query(
            "INSERT INTO discord_a2ui_cards
                 (unit_key, block_index, snapshot, original_json, original_fence)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(Json(unit))
        .bind(block.block_index as i64)
        .bind(block.surface.snapshot())
        .bind(block.original_json)
        .bind(&reply.body[block.fence_range.clone()])
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

pub async fn load(pool: &PgPool, key: &CardKey<'_>) -> Result<Option<CardRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT status, body_message_id, card_message_id, snapshot, revision,
                original_json, original_fence, created_at
         FROM discord_a2ui_cards
         WHERE unit_key = $1 AND block_index = $2",
    )
    .bind(Json(key.unit))
    .bind(key.block_index)
    .fetch_optional(pool)
    .await
}

/// Applies an interaction snapshot to a posted card at the expected revision.
pub async fn compare_and_swap(
    pool: &PgPool,
    key: &CardKey<'_>,
    expected_revision: i64,
    snapshot: &Value,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE discord_a2ui_cards
         SET revision = revision + 1, snapshot = $4
         WHERE unit_key = $1 AND block_index = $2
           AND revision = $3 AND status = 'posted'
         RETURNING revision",
    )
    .bind(Json(key.unit))
    .bind(key.block_index)
    .bind(expected_revision)
    .bind(snapshot)
    .fetch_optional(pool)
    .await
}
