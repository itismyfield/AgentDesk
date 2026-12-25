//! Channel footer preferences shared by the Discord gateway and execution writer.

use poise::serenity_prelude::ChannelId;
use sqlx::PgPool;

use super::channel_prefs::{change, load};
use crate::services::channel_roles::config_projection::inherited_settings_parent;

fn key(channel: u64) -> String {
    format!("discord_usage_footer:{channel}")
}

fn shown(saved: Option<&str>) -> bool {
    saved != Some("false")
}

async fn inherited(pool: &PgPool, channel: u64) -> Result<Option<String>, String> {
    match inherited_settings_parent(ChannelId::new(channel)) {
        Some((parent, _)) => load(pool, &key(parent.get())).await,
        None => Ok(None),
    }
}

async fn resolved(pool: &PgPool, channel: u64) -> Result<Option<String>, String> {
    match load(pool, &key(channel)).await? {
        Some(own) => Ok(Some(own)),
        None => inherited(pool, channel).await,
    }
}

pub async fn enabled(pool: Option<&PgPool>, channel: u64) -> bool {
    let Some(pool) = pool else { return true };
    match resolved(pool, channel).await {
        Ok(saved) => shown(saved.as_deref()),
        Err(error) => {
            tracing::warn!(channel, %error, "usage footer preference read failed");
            false
        }
    }
}

pub async fn update(
    pool: Option<&PgPool>,
    channel: u64,
    requested: Option<bool>,
) -> Result<bool, String> {
    let pool = pool.ok_or("shared database unavailable")?;
    let parent = match requested {
        Some(_) => None,
        None => inherited(pool, channel).await?,
    };
    let mut next = true;
    change(pool, &key(channel), |saved| {
        next = requested.unwrap_or(!shown(saved.or(parent).as_deref()));
        Ok(Some(next.to_string()))
    })
    .await?;
    Ok(next)
}
