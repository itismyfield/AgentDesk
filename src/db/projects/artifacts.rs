use serde::Serialize;
use sqlx::{FromRow, PgPool};

use crate::error::AppResult;

#[derive(Clone, Debug, FromRow, Serialize)]
pub struct Stored {
    pub hash: String,
    pub node_id: String,
    pub bytes: i64,
    pub media_type: String,
    pub name: String,
}

pub async fn put(pool: &PgPool, new: &Stored) -> AppResult<Stored> {
    let stored = sqlx::query_as(
        "INSERT INTO artifacts (hash, node_id, bytes, media_type, name) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (hash) DO UPDATE SET hash = EXCLUDED.hash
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

pub async fn get(pool: &PgPool, hash: &str) -> AppResult<Option<Stored>> {
    let stored = sqlx::query_as(
        "SELECT hash, node_id, bytes, media_type, name FROM artifacts WHERE hash = $1",
    );
    Ok(stored.bind(hash).fetch_optional(pool).await?)
}
