use anyhow::{Context, Result};

pub(crate) fn run(state: crate::bootstrap::BootstrapState) -> Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async move { launch_server(state).await })
}

async fn launch_server(state: crate::bootstrap::BootstrapState) -> Result<()> {
    crate::services::process_boot::schedule_memory_sample();
    let crate::bootstrap::BootstrapState { mut config } = state;

    let pg_pool = crate::services::settings::startup::connect(&config)
        .await
        .map_err(anyhow::Error::msg)
        .context("Failed to init PostgreSQL")?;

    if let Some(pool) = pg_pool.as_ref() {
        crate::db::postgres::with_startup_advisory_lock(pool, || async {
            crate::db::postgres::migrate(pool).await?;
            if let Some(root) = crate::config::runtime_root().as_ref() {
                let loaded = crate::services::discord_config_audit::load_runtime_config(root)
                    .map_err(|error| {
                        format!("Failed to reload config after PG migration: {error}")
                    })?;
                config =
                    crate::services::discord_config_audit::audit_and_reconcile_config_with_pool(
                        root, loaded, false, pool,
                    )
                    .await
                    .config;
            }
            crate::services::settings::startup::startup_reseed_with_warmup_pool(pool, &config).await
        })
        .await
        .map_err(anyhow::Error::msg)
        .context("Failed to init PostgreSQL")?;
    }
    after_database_ready(&config, pg_pool.as_ref(), || {
        serve(&config, pg_pool.clone())
    })
    .await
}

async fn serve(config: &crate::config::Config, pg_pool: Option<sqlx::PgPool>) -> Result<()> {
    tracing::info!(
        "AgentDesk v{} starting on {}:{}",
        env!("CARGO_PKG_VERSION"),
        config.server.host,
        config.server.port
    );

    crate::server::run(config.clone(), None, pg_pool, |_| {})
        .await
        .context("Server error")?;

    Ok(())
}

pub(crate) async fn after_database_ready<F, Fut>(
    config: &crate::config::Config,
    pool: Option<&sqlx::PgPool>,
    serve: F,
) -> Result<()>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    crate::bootstrap::prepare_and_install_boot_snapshots(config, pool).await?;
    let _config_hot_reload_guard = crate::config_live_reload::start(
        crate::config::resolved_config_path(),
        config.config_hot_reload,
        crate::services::tui_o::channel_policy::writer_boot,
    );
    serve().await
}

#[cfg(test)]
pub(crate) mod ke_turn_tests;
