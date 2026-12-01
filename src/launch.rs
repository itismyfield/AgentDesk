use anyhow::{Context, Result};

pub(crate) fn run(state: crate::bootstrap::BootstrapState) -> Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async move { launch_server(state).await })
}

async fn launch_server(state: crate::bootstrap::BootstrapState) -> Result<()> {
    let crate::bootstrap::BootstrapState { mut config } = state;

    let pipeline_path = config.policies.dir.join("default-pipeline.yaml");
    if pipeline_path.exists() {
        crate::pipeline::load(&pipeline_path).context("Failed to load pipeline definition")?;
        tracing::info!("Pipeline loaded: {}", pipeline_path.display());
    }

    let pg_pool = crate::db::postgres::connect(&config)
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
                config = crate::services::discord_config_audit::audit_and_reconcile_config_only(
                    root,
                    loaded.config,
                    loaded.path,
                    loaded.existed,
                    false,
                )
                .map_err(|error| {
                    format!("Failed to persist config audit after PG migration: {error}")
                })?
                .config;
            }
            crate::services::settings::startup::startup_reseed_with_warmup_pool(pool, &config).await
        })
        .await
        .map_err(anyhow::Error::msg)
        .context("Failed to init PostgreSQL")?;
    }
    if let Some(pool) = pg_pool.as_ref() {
        crate::services::agent_recovery::hydrate_from_pg(pool).await;
    }
    after_database_ready(&config, pg_pool.as_ref(), || {
        serve(&config, pg_pool.clone())
    })
    .await
}

async fn serve(config: &crate::config::Config, pg_pool: Option<sqlx::PgPool>) -> Result<()> {
    let engine = crate::engine::PolicyEngine::new_with_pg(
        config,
        pg_pool.clone(),
        crate::services::discord::health::slot_row_host_refusal,
    )
    .context("Failed to init policy engine")?;

    tracing::info!(
        "AgentDesk v{} starting on {}:{}",
        env!("CARGO_PKG_VERSION"),
        config.server.host,
        config.server.port
    );

    crate::server::run(config.clone(), engine, None, pg_pool)
        .await
        .context("Server error")?;

    Ok(())
}

macro_rules! __upper_host_vis_79 {
    ($v79_0:vis) => {
$v79_0 async fn after_database_ready<F, Fut>(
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
    );
    serve().await
}
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_79!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_79!(pub(crate));

#[cfg(test)]
mod ke_engine_tests;
#[cfg(test)]
pub(crate) mod ke_turn_tests;
#[cfg(all(test, unix))]
mod ke_turn_unix_tests;
