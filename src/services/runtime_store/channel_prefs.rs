use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::db::postgres::shared_config::{delete_kv_meta, put_kv_meta};
use crate::domain::host_observation::EffortResume;
use crate::services::session_host::terminal_choice::{
    Mode, Range, Restored, changes, end_switch, install_ranges, restored, switch_mode,
};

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
    change_in(&mut tx, key, next).await?;
    tx.commit().await.map_err(text)
}

async fn change_in(
    tx: &mut sqlx::PgConnection,
    key: &str,
    next: impl FnOnce(Option<String>) -> Result<Option<String>, String>,
) -> Result<(), String> {
    let text = |error: sqlx::Error| error.to_string();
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
    Ok(())
}

const TERMINAL: &str = "channel_pref:terminal:";
pub(crate) const MOVE: &str = "channel_pref:terminal_move:";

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

const SURFACE: &str = "channel_pref:tuimode:";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Surface {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    #[serde(default)]
    pub applied: Mode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ranges: Vec<Range>,
}

fn read_surface(value: &str) -> Result<Surface, String> {
    serde_json::from_str(value).map_err(|error| format!("channel mode: {error}"))
}

fn next_surface(
    saved: Option<String>,
    update: impl FnOnce(&mut Surface),
) -> Result<(Surface, String), String> {
    let mut surface = saved
        .as_deref()
        .map_or(Ok(Surface::default()), read_surface)?;
    update(&mut surface);
    let value = serde_json::to_string(&surface).map_err(|error| error.to_string())?;
    Ok((surface, value))
}

pub async fn change_surface(
    pool: &PgPool,
    channel: u64,
    update: impl FnOnce(&mut Surface),
) -> Result<(), String> {
    let mut ranges = Vec::new();
    let key = format!("{SURFACE}{channel}");
    change(pool, &key, |saved| {
        let (surface, value) = next_surface(saved, update)?;
        ranges = surface.ranges;
        Ok(Some(value))
    })
    .await?;
    install_ranges(channel, ranges);
    Ok(())
}

pub async fn restore_direct_choices(pool: &PgPool) -> Result<(), String> {
    restored(restore_surfaces(pool, |saved| std::future::ready(Ok(saved))).await)
}

pub async fn restore_direct_mode(pool: &PgPool, channel: u64) -> Result<(), String> {
    restore_direct_choices(pool).await?;
    let claude = crate::services::provider::ProviderKind::Claude;
    crate::services::session_host::surface_policy::mode(&claude, channel).map(drop)
}

pub async fn surfaces(pool: &PgPool) -> Result<HashMap<u64, Result<Surface, String>>, String> {
    let saved = by_channel(pool, SURFACE).await?.into_iter();
    let read = |(channel, value): (u64, String)| (channel, read_surface(&value));
    Ok(saved.map(read).collect())
}

pub(crate) async fn restore_surfaces<F: Future<Output = Result<Restored, String>> + Send>(
    pool: &PgPool,
    update: impl Fn(Restored) -> F,
) -> Result<(), String> {
    loop {
        let seen = changes();
        let mut saved = Restored::default();
        for (channel, read) in surfaces(pool).await? {
            let mode = read.map(|surface| {
                saved.ranges.insert(channel, surface.ranges);
                surface.mode
            });
            saved.modes.insert(channel, mode);
        }
        if update(saved).await?.install(seen) {
            return Ok(());
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalMove {
    pub host: String,
    pub resume: Option<EffortResume>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
}

pub type SavedMove = Result<TerminalMove, String>;

pub async fn terminal_moves(pool: &PgPool) -> Result<Vec<(u64, SavedMove)>, String> {
    let saved = by_channel(pool, MOVE).await?.into_iter();
    let read = |(channel, value): (u64, String)| {
        let read = serde_json::from_str(&value);
        (
            channel,
            read.map_err(|error| format!("channel move: {error}")),
        )
    };
    Ok(saved.map(read).collect())
}

pub async fn begin_terminal_move<'e>(
    db: impl sqlx::PgExecutor<'e>,
    channel: u64,
    moved: &TerminalMove,
) -> Result<(), String> {
    let value = serde_json::to_string(moved).map_err(|error| error.to_string())?;
    let put = put_kv_meta(db, &format!("{MOVE}{channel}"), &value).await;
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
        crate::db::dispatched_sessions::hosted_execution::external::mark_managed(&mut *tx, channel)
            .await
            .map_err(text)?;
    }
    delete_kv_meta(&mut *tx, &[&format!("{MOVE}{channel}")]).await?;
    tx.commit().await.map_err(text)
}

pub async fn settle_move(pool: &PgPool, channel: u64, arrived: Option<&str>) -> Result<(), String> {
    match arrived.and(switch_mode(channel)) {
        Some(mode) => {
            let text = |error: sqlx::Error| error.to_string();
            let mut tx = pool.begin().await.map_err(text)?;
            change_in(&mut tx, &format!("{SURFACE}{channel}"), |saved| {
                let (_, value) = next_surface(saved, |surface| {
                    (surface.mode, surface.applied) = (Some(mode), mode);
                })?;
                Ok(Some(value))
            })
            .await?;
            delete_kv_meta(&mut *tx, &[&format!("{MOVE}{channel}")]).await?;
            tx.commit().await.map_err(text)?;
        }
        None => end_terminal_move(pool, channel, arrived).await?,
    }
    end_switch(channel, arrived.is_some());
    Ok(())
}
