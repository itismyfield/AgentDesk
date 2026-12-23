//! Per-channel preferences in `kv_meta`, shared by the Discord gateway and execution writer.

use std::collections::HashMap;

use sqlx::PgPool;

use crate::domain::host_observation::HostKind;

const TERMINAL: &str = "channel_pref:terminal:";

fn footer_key(channel: u64) -> String {
    format!("discord_usage_footer:{channel}")
}

/// Stores `value`; `None` flips the stored boolean. The conflict update locks the row it reads.
async fn write(pool: &PgPool, key: String, value: Option<&str>) -> Result<String, String> {
    sqlx::query_scalar(
        "INSERT INTO kv_meta (key, value) VALUES ($1, COALESCE($2, 'false'))
         ON CONFLICT (key) DO UPDATE
         SET value = COALESCE($2, (NOT kv_meta.value::boolean)::text)
         RETURNING value",
    )
    .bind(key)
    .bind(value)
    .fetch_one(pool)
    .await
    .map_err(|error| error.to_string())
}

pub async fn usage_footer(pool: Option<&PgPool>, channel: u64) -> bool {
    let Some(pool) = pool else { return true };
    match sqlx::query_scalar::<_, bool>("SELECT value::boolean FROM kv_meta WHERE key = $1")
        .bind(footer_key(channel))
        .fetch_optional(pool)
        .await
    {
        Ok(saved) => saved.unwrap_or(true),
        Err(error) => {
            tracing::warn!(channel, %error, "usage footer preference read failed");
            false
        }
    }
}

pub async fn update_usage_footer(
    pool: Option<&PgPool>,
    channel: u64,
    requested: Option<bool>,
) -> Result<bool, String> {
    let pool = pool.ok_or("shared database unavailable")?;
    let requested = requested.map(|on| if on { "true" } else { "false" });
    Ok(write(pool, footer_key(channel), requested).await? == "true")
}

/// The session host `/terminal` last moved each channel to.
pub async fn terminals(pool: &PgPool) -> Result<HashMap<u64, HostKind>, String> {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT key, value FROM kv_meta WHERE starts_with(key, $1)")
            .bind(TERMINAL)
            .fetch_all(pool)
            .await
            .map_err(|error| error.to_string())?;
    let saved = rows.iter().filter_map(|(key, value)| {
        let channel = key.strip_prefix(TERMINAL)?.parse().ok()?;
        Some((channel, HostKind::from_persisted(value)?))
    });
    Ok(saved.collect())
}

pub async fn save_terminal(pool: &PgPool, channel: u64, host: HostKind) -> Result<(), String> {
    let key = format!("{TERMINAL}{channel}");
    write(pool, key, Some(host.as_str())).await.map(drop)
}
