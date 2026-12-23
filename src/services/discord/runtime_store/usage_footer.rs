//! Channel footer preferences shared by the Discord gateway and execution writer.

use sqlx::PgPool;

use super::channel_prefs::{change, load};

fn key(channel: u64) -> String {
    format!("discord_usage_footer:{channel}")
}

fn shown(saved: Option<&str>) -> bool {
    saved != Some("false")
}

pub async fn enabled(pool: Option<&PgPool>, channel: u64) -> bool {
    let Some(pool) = pool else { return true };
    match load(pool, &key(channel)).await {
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
    let mut next = true;
    change(pool, &key(channel), |saved| {
        next = requested.unwrap_or(!shown(saved.as_deref()));
        Ok(Some(next.to_string()))
    })
    .await?;
    Ok(next)
}
