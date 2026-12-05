use std::ops::Range;

use adk_runtime::services::tui_o::shadow::{PieceDigest, UnitKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{PgExecutor, PgPool, types::Json};

#[derive(Debug, PartialEq, Eq)]
pub enum Projection {
    Keep,
    HideV1(HiddenProjection),
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct HiddenProjection {
    pub original_sha256: String,
    pub removed_ranges: Vec<Range<usize>>,
    pub projection_version: u32,
    pub split_version: u32,
    pub last_index: u32,
    pub piece_digests: Vec<PieceDigest>,
}

pub fn capture_enabled(channel_opted_in: bool, already_sealed: bool) -> bool {
    channel_opted_in && !already_sealed
}

impl HiddenProjection {
    pub fn new(
        original: &str,
        removed_ranges: Vec<Range<usize>>,
        split_version: u32,
        piece_digests: Vec<PieceDigest>,
    ) -> Option<Self> {
        if removed_ranges.is_empty()
            || removed_ranges
                .iter()
                .any(|range| range.is_empty() || original.get(range.clone()).is_none())
            || removed_ranges
                .windows(2)
                .any(|pair| pair[0].end > pair[1].start)
        {
            return None;
        }
        let last_index = piece_digests.last()?.index;
        Some(Self {
            original_sha256: hex::encode(Sha256::digest(original.as_bytes())),
            removed_ranges,
            projection_version: 1,
            split_version,
            last_index,
            piece_digests,
        })
    }
}

pub async fn record_keep(pool: &PgPool, unit: &UnitKey) -> Result<bool, sqlx::Error> {
    record_projection(pool, unit, &Projection::Keep).await
}

pub(super) async fn record_projection<'e>(
    executor: impl PgExecutor<'e>,
    unit: &UnitKey,
    projection: &Projection,
) -> Result<bool, sqlx::Error> {
    let (decision, hide) = match projection {
        Projection::Keep => ("keep", None),
        Projection::HideV1(hide) => ("hide_v1", Some(Json(hide))),
    };
    let inserted = sqlx::query(
        "INSERT INTO a2ui_unit_projection (unit_key, decision, hide)
         VALUES ($1, $2, $3) ON CONFLICT (unit_key) DO NOTHING",
    )
    .bind(Json(unit))
    .bind(decision)
    .bind(hide)
    .execute(executor)
    .await?;
    Ok(inserted.rows_affected() == 1)
}

pub async fn load_projection(
    pool: &PgPool,
    unit: &UnitKey,
) -> Result<Option<Projection>, sqlx::Error> {
    let row: Option<Option<Json<HiddenProjection>>> =
        sqlx::query_scalar("SELECT hide FROM a2ui_unit_projection WHERE unit_key = $1")
            .bind(Json(unit))
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|hide| hide.map_or(Projection::Keep, |Json(hide)| Projection::HideV1(hide))))
}
