use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::db::postgres::shared_config::{delete_kv_meta, put_kv_meta};
use crate::domain::host_observation::EffortResume;

pub(super) async fn load(pool: &PgPool, key: &str) -> Result<Option<String>, String> {
    sqlx::query_scalar("SELECT value FROM kv_meta WHERE key = $1")
        .bind(key)
        .fetch_optional(pool)
        .await
        .map_err(|error| error.to_string())
}

pub(super) async fn change(
    pool: &PgPool,
    key: &str,
    next: impl FnOnce(Option<String>) -> Result<Option<String>, String>,
) -> Result<(), String> {
    let text = |error: sqlx::Error| error.to_string();
    let mut tx = pool.begin().await.map_err(text)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(key)
        .execute(&mut *tx)
        .await
        .map_err(text)?;
    let saved = sqlx::query_scalar("SELECT value FROM kv_meta WHERE key = $1 FOR UPDATE")
        .bind(key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(text)?;
    if let Some(value) = next(saved)? {
        put_kv_meta(&mut *tx, key, &value).await.map_err(text)?;
    }
    tx.commit().await.map_err(text)
}

const TERMINAL: &str = "channel_pref:terminal:";
const MOVE: &str = "channel_pref:terminal_move:";

async fn by_channel(pool: &PgPool, prefix: &str) -> Result<HashMap<u64, String>, String> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT key, value FROM kv_meta WHERE starts_with(key, $1)")
            .bind(prefix)
            .fetch_all(pool)
            .await
            .map_err(|error| error.to_string())?;
    let saved = rows.iter().filter_map(|(key, value)| {
        let channel = key.strip_prefix(prefix)?.parse().ok()?;
        Some((channel, value.clone()))
    });
    Ok(saved.collect())
}

pub async fn terminals(pool: &PgPool) -> Result<HashMap<u64, String>, String> {
    by_channel(pool, TERMINAL).await
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalMove {
    pub host: String,
    pub resume: Option<EffortResume>,
}

pub async fn terminal_moves(pool: &PgPool) -> Result<Vec<(u64, TerminalMove)>, String> {
    let saved = by_channel(pool, MOVE).await?.into_iter();
    let read = |(channel, value): (u64, String)| {
        let read = serde_json::from_str(&value).map_err(|error| error.to_string());
        Ok((channel, read?))
    };
    saved.map(read).collect()
}

pub async fn begin_terminal_move(
    pool: &PgPool,
    channel: u64,
    moved: &TerminalMove,
) -> Result<(), String> {
    let value = serde_json::to_string(moved).map_err(|error| error.to_string())?;
    let put = put_kv_meta(pool, &format!("{MOVE}{channel}"), &value).await;
    put.map_err(|error| error.to_string())
}

pub async fn end_terminal_move(
    pool: &PgPool,
    channel: u64,
    saved: Option<&str>,
) -> Result<(), String> {
    let text = |error: sqlx::Error| error.to_string();
    let mut tx = pool.begin().await.map_err(text)?;
    if let Some(host) = saved {
        put_kv_meta(&mut *tx, &format!("{TERMINAL}{channel}"), host)
            .await
            .map_err(text)?;
        sqlx::query("UPDATE external_threads SET bind_state='managed' WHERE thread_id=$1 AND bind_state='registered'")
            .bind(channel.to_string())
            .execute(&mut *tx)
            .await
            .map_err(text)?;
    }
    delete_kv_meta(&mut *tx, &[&format!("{MOVE}{channel}")]).await?;
    tx.commit().await.map_err(text)
}
