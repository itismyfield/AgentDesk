mod client;
#[cfg(test)]
pub(crate) use client::list_parameters;
pub(crate) mod sync;

use std::time::Duration;

use sqlx::PgPool;

use crate::config::GoogleCalendarConfig;
use crate::db::integration_sync;

pub(crate) fn request_sync(pool: &PgPool, config: &GoogleCalendarConfig, session_hash: String) {
    let pool = pool.clone();
    let config = config.clone();
    tokio::spawn(async move {
        if run(&pool, &config, &session_hash).await.is_err() {
            tracing::warn!("Google Calendar persistence unavailable");
        }
    });
}

async fn run(
    pool: &PgPool,
    config: &GoogleCalendarConfig,
    session_hash: &str,
) -> Result<(), sqlx::Error> {
    let owner = &config.owner_id;
    let calendar = &config.calendar_id;
    let Some(lease) = integration_sync::claim(pool, owner, calendar, session_hash).await? else {
        return Ok(());
    };
    let client = tokio::time::timeout(
        Duration::from_secs(25),
        client::GoogleClient::connect(&config.credentials_file, calendar),
    )
    .await;
    match client {
        Ok(Ok(client)) => sync::run_claimed(pool, owner, calendar, &lease, &client).await?,
        Ok(Err(error)) => {
            integration_sync::fail(pool, owner, calendar, &lease, error.reason()).await?
        }
        Err(_) => {
            integration_sync::fail(
                pool,
                owner,
                calendar,
                &lease,
                sync::SyncError::Unreachable.reason(),
            )
            .await?
        }
    }
    Ok(())
}
