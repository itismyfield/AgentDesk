use serde::Serialize;
use sqlx::{FromRow, PgPool};

use super::error::Result;

#[derive(Clone, Debug, FromRow, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectStoredArtifact"))]
pub struct Stored {
    pub hash: String,
    pub node_id: String,
    pub bytes: i64,
    pub media_type: String,
    pub name: String,
}

pub async fn put(pool: &PgPool, new: &Stored) -> Result<Stored> {
    let stored = sqlx::query_as(
        "INSERT INTO artifacts (hash, node_id, bytes, media_type, name) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (hash) DO UPDATE SET node_id = EXCLUDED.node_id, created_at = NOW()
         RETURNING hash, node_id, bytes, media_type, name",
    )
    .bind(&new.hash)
    .bind(&new.node_id)
    .bind(new.bytes)
    .bind(&new.media_type)
    .bind(&new.name)
    .fetch_one(pool)
    .await?;
    Ok(stored)
}

pub async fn get(pool: &PgPool, hash: &str) -> Result<Option<Stored>> {
    let stored = sqlx::query_as(
        "SELECT hash, node_id, bytes, media_type, name FROM artifacts WHERE hash = $1",
    );
    Ok(stored.bind(hash).fetch_optional(pool).await?)
}

pub async fn forget(pool: &PgPool, days: i32) -> Result<()> {
    sqlx::query(
        "WITH kept AS (
             SELECT DISTINCT hash #>> '{}' AS hash
             FROM projects p JOIN project_items i ON i.project_id = p.id
             LEFT JOIN stage_runs r ON r.item_uid = i.uid
             CROSS JOIN LATERAL jsonb_path_query(
                 jsonb_build_array(r.outputs, i.input, i.pinned_spec,
                    CASE WHEN r.outcome IN ('passed', 'failed', 'rejected') THEN r.evidence->'screen_results' END),
                 '$.** ? (@ starts with \"sha256:\")') hash
             WHERE p.status <> 'archived')
         DELETE FROM artifacts a WHERE created_at < NOW() - make_interval(days => $1)
           AND NOT EXISTS (SELECT 1 FROM kept WHERE kept.hash = a.hash)",
    )
    .bind(days)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn known(pool: &PgPool, hashes: &[String]) -> Result<Vec<String>> {
    let known = sqlx::query_scalar("SELECT hash FROM artifacts WHERE hash = ANY($1)");
    Ok(known.bind(hashes).fetch_all(pool).await?)
}
