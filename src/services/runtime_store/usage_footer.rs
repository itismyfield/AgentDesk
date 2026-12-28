use crate::domain::ids::ChannelId;
use sqlx::PgPool;

use crate::db::postgres::shared_config::Setting;
use crate::services::channel_roles::config_projection::inherited_settings_parent;

const FOOTER: &str = "discord_usage_footer";

fn shown(saved: Option<&str>) -> bool {
    saved != Some("false")
}

async fn own(pool: &PgPool, channel: u64) -> Result<Option<String>, String> {
    Setting(FOOTER, &channel.to_string())
        .read(pool)
        .await
        .map_err(|error| error.to_string())
}

async fn inherited(pool: &PgPool, channel: u64) -> Result<Option<String>, String> {
    match inherited_settings_parent(ChannelId::new(channel)) {
        Some((parent, _)) => own(pool, parent.get()).await,
        None => Ok(None),
    }
}

async fn resolved(pool: &PgPool, channel: u64) -> Result<Option<String>, String> {
    match own(pool, channel).await? {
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
    let text = |error: sqlx::Error| error.to_string();
    let mut tx = pool.begin().await.map_err(text)?;
    let channel = channel.to_string();
    let setting = Setting(FOOTER, &channel);
    let saved = setting.lock_preference(&mut tx).await.map_err(text)?;
    let next = requested.unwrap_or(!shown(saved.or(parent).as_deref()));
    setting
        .put(&mut *tx, &next.to_string(), false)
        .await
        .map_err(text)?;
    tx.commit().await.map_err(text)?;
    Ok(next)
}
