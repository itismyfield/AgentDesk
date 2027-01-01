use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::db::postgres::shared_config::{self, Setting, TERMINAL_MOVE as MOVE};
use crate::services::session_host::terminal_choice::{
    Mode, Range, Restored, changes, end_switch, install_ranges, restored, switch_mode,
};

fn text(error: sqlx::Error) -> String {
    error.to_string()
}

const TERMINAL: &str = "channel_pref:terminal";
const SURFACE: &str = "channel_pref:tuimode";

async fn by_channel(pool: &PgPool, name: &str) -> Result<HashMap<u64, String>, String> {
    let rows = shared_config::named_values(pool, name)
        .await
        .map_err(text)?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, value)| Some((id.parse().ok()?, value)))
        .collect())
}

pub async fn terminals(pool: &PgPool) -> Result<HashMap<u64, String>, String> {
    by_channel(pool, TERMINAL).await
}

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

async fn save_surface(
    tx: &mut sqlx::PgConnection,
    channel: u64,
    update: impl FnOnce(&mut Surface),
) -> Result<Surface, String> {
    let id = channel.to_string();
    let setting = Setting(SURFACE, &id);
    let saved = setting.lock_preference(tx).await.map_err(text)?;
    let mut surface = saved
        .as_deref()
        .map_or(Ok(Surface::default()), read_surface)?;
    update(&mut surface);
    let value = serde_json::to_string(&surface).map_err(|error| error.to_string())?;
    setting.put(tx, &value, false).await.map_err(text)?;
    Ok(surface)
}

pub async fn change_surface(
    pool: &PgPool,
    channel: u64,
    update: impl FnOnce(&mut Surface),
) -> Result<(), String> {
    let mut tx = pool.begin().await.map_err(text)?;
    let surface = save_surface(&mut tx, channel, update).await?;
    tx.commit().await.map_err(text)?;
    install_ranges(channel, surface.ranges);
    Ok(())
}

pub async fn restore_direct_choices(pool: &PgPool) -> Result<(), String> {
    restored(restore_surfaces(pool, |saved| std::future::ready(Ok(saved))).await)
}

pub async fn restore_direct_mode(pool: &PgPool, channel: u64) -> Result<(), String> {
    restore_direct_choices(pool).await?;
    let claude = crate::domain::provider::ProviderKind::Claude;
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
        for (id, raw) in by_channel(pool, "channel_ai").await? {
            let state = serde_json::from_str(&raw).map_err(|e| format!("channel AI: {e}"))?;
            if let Some((next, old)) =
                crate::db::agents::selection_from(&state).map_err(|e| e.to_string())?
            {
                saved
                    .selected
                    .insert(id, old.unwrap_or(next).as_str().into());
            }
        }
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

pub type TerminalMove = crate::services::session_host::terminal_choice::Moving<String>;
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

#[derive(PartialEq, Deserialize)]
pub struct Asked {
    pub node: String,
    pub provider: String,
    pub at: chrono::DateTime<chrono::Utc>,
    #[serde(default)]
    pub new: bool,
    #[serde(default)]
    pub order: u64,
    #[serde(default)]
    pub changed: bool,
}

fn read_asked(value: &str) -> Option<Asked> {
    let mut value: serde_json::Value = serde_json::from_str(value).ok()?;
    serde_json::from_value(value.get_mut("asked")?.take()).ok()
}

pub async fn asked_moves(pool: &PgPool) -> Result<HashMap<u64, Asked>, String> {
    let read = |(channel, value): (u64, String)| Some((channel, read_asked(&value)?));
    let saved = by_channel(pool, MOVE).await?.into_iter();
    Ok(saved.filter_map(read).collect())
}

pub async fn end_asked_move(pool: &PgPool, channel: u64, asked: &Asked) -> Result<(), String> {
    let id = channel.to_string();
    let setting = Setting(MOVE, &id);
    match setting.read(pool).await.map_err(text)? {
        Some(saved) if read_asked(&saved).as_ref() == Some(asked) => {
            let ended = setting.delete_value(pool, &saved).await;
            ended.map(drop).map_err(text)
        }
        _ => Ok(()),
    }
}

pub async fn choose_next(
    pool: &PgPool,
    channel: u64,
    order: u64,
    (mode, new): (Mode, bool),
) -> Result<(), String> {
    let id = channel.to_string();
    let setting = Setting(MOVE, &id);
    let mut tx = pool.begin().await.map_err(text)?;
    let Some(saved) = setting.lock_preference(&mut tx).await.map_err(text)? else {
        return Ok(());
    };
    let mut saved: serde_json::Value =
        serde_json::from_str(&saved).map_err(|error| error.to_string())?;
    if !saved["asked"].is_object()
        || !saved["mode"].is_string()
        || saved["asked"]["order"].as_u64() > Some(order)
    {
        return Ok(());
    }
    saved["mode"] = serde_json::json!(mode);
    saved["asked"]["order"] = order.into();
    saved["asked"]["changed"] = true.into();
    saved["asked"]["new"] = new.into();
    let value = saved.to_string();
    setting.put(&mut *tx, &value, false).await.map_err(text)?;
    tx.commit().await.map_err(text)
}

pub async fn clear_move_field(pool: &PgPool, channel: u64, field: &str) -> Result<(), String> {
    let id = channel.to_string();
    let cleared = Setting(MOVE, &id).merge(pool, serde_json::json!({ field: null }));
    cleared.await.map(drop).map_err(text)
}

pub async fn begin_terminal_move<'e>(
    db: impl sqlx::PgExecutor<'e>,
    channel: u64,
    moved: &impl Serialize,
) -> Result<(), String> {
    let value = serde_json::to_string(moved).map_err(|error| error.to_string())?;
    Setting(MOVE, &channel.to_string())
        .put(db, &value, false)
        .await
        .map_err(text)
}

pub async fn end_terminal_move(
    pool: &PgPool,
    channel: u64,
    saved: Option<&str>,
) -> Result<(), String> {
    let mut tx = pool.begin().await.map_err(text)?;
    if let Some(host) = saved {
        Setting(TERMINAL, &channel.to_string())
            .put(&mut *tx, host, false)
            .await
            .map_err(text)?;
        crate::db::dispatched_sessions::hosted_execution::external::mark_managed(&mut *tx, channel)
            .await
            .map_err(text)?;
    }
    shared_config::delete_settings(&mut *tx, &[MOVE], &channel.to_string()).await?;
    tx.commit().await.map_err(text)
}

pub async fn settle_move(pool: &PgPool, channel: u64, arrived: Option<&str>) -> Result<(), String> {
    match arrived.and(switch_mode(channel)) {
        Some(mode) => {
            let mut tx = pool.begin().await.map_err(text)?;
            save_surface(&mut tx, channel, |surface| {
                (surface.mode, surface.applied) = (Some(mode), mode);
            })
            .await?;
            shared_config::delete_settings(&mut *tx, &[MOVE], &channel.to_string()).await?;
            tx.commit().await.map_err(text)?;
        }
        None => end_terminal_move(pool, channel, arrived).await?,
    }
    end_switch(channel, arrived.is_some());
    Ok(())
}
