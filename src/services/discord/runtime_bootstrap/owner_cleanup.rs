//! Local control work is independent of provider execution and the gateway role.
use super::*;
use crate::logging::pg_census;
use crate::services::claude_tui::hook_relay::failure_sweep;
use crate::services::cluster::intake_router_hook::owner_record::cleanup;
use std::collections::HashSet;
use std::sync::Mutex;
use tracing::Instrument as _;

pub(super) fn spawn(shared: &Arc<SharedData>, provider: &ProviderKind) {
    let Some(pool) = shared.pg_pool.clone() else {
        return;
    };
    let shared = shared.clone();
    let provider = provider.clone();
    let running = Arc::new(Mutex::new(HashSet::new()));
    crate::services::resident_loops::spawn_resident(
        format!("{}:owner_cleanup", provider.as_str()),
        async move {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                if provider == ProviderKind::Claude
                    && let Some(root) = crate::config::runtime_root()
                {
                    drop(failure_sweep::sweep_due(root, "claude", chrono::Utc::now()));
                }
                publish_routing_owner(&shared, &provider).await;
                if let Err(error) = cleanup::advance_pending(&pool, provider.as_str())
                    .instrument(pg_census::path("owner_cleanup.advance_pending"))
                    .await
                {
                    tracing::warn!(%error,"stored owner transition remains pending");
                }
                let config = crate::config_live_reload::current();
                let tui_o = config
                    .as_ref()
                    .map(|config| crate::services::tui_o::channel_policy::tui_o_of(config));
                refresh_writers(&shared, &provider, tui_o).await;
                let configured = crate::services::tui_o::cutover::boot_snapshot()
                    .and_then(|s| s.configured_id().map(str::to_owned));
                let Ok(local) =
                    super::o_writer_host::local_id(configured.as_deref(), Duration::from_secs(10))
                        .await
                else {
                    continue;
                };
                let rows = match tokio::time::timeout(
                    Duration::from_secs(3),
                    cleanup::due(&pool, provider.as_str(), &local)
                        .instrument(pg_census::path("owner_cleanup.due")),
                )
                .await
                {
                    Ok(Ok(rows)) => rows,
                    error => {
                        tracing::warn!(?error, "owner cleanup read deferred");
                        continue;
                    }
                };
                for row in rows {
                    if !running
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(row.id)
                    {
                        continue;
                    }
                    let pool = pool.clone();
                    let shared = shared.clone();
                    let running = running.clone();
                    tokio::spawn(async move {
                        struct Running(Arc<Mutex<HashSet<i64>>>, i64);
                        impl Drop for Running {
                            fn drop(&mut self) {
                                self.0
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .remove(&self.1);
                            }
                        }
                        let _running = Running(running, row.id);
                        let result = reconcile_one(&pool, &shared, &row).await;
                        if let Err(error) = result {
                            tracing::warn!(%error,operation=%row.routing_cleanup.operation,"owner cleanup retry retained");
                        }
                    });
                }
            }
        },
    );
}

pub(super) async fn refresh_writers(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    config: Option<&crate::services::tui_o::shadow::tap::TuiOConfig>,
) {
    super::owner_execution::refresh(provider, shared.pg_pool.as_ref())
        .instrument(pg_census::path("owner_cleanup.execution_refresh"))
        .await;
    super::o_writer_host::resume_gateway(shared, provider, config).await;
    if config.is_some() {
        super::o_writer_host::spawn_execution(shared, provider, config);
    }
}

/// This runtime vouches only for itself: control is this loop, REST is its own prepared client.
pub(super) async fn publish_routing_owner(shared: &SharedData, provider: &ProviderKind) {
    let rest = super::o_writer_host::prepare_owner_rest(shared).await;
    crate::services::cluster::intake_worker_capabilities::publish_routing_owner(
        provider.as_str(),
        rest,
    );
}

async fn reconcile_one(
    pool: &sqlx::PgPool,
    shared: &Arc<SharedData>,
    row: &cleanup::Record,
) -> Result<(), sqlx::Error> {
    cleanup::advance(pool, row.id).await?;
    let Some(claimed) = cleanup::claim(pool, row).await? else {
        return Ok(());
    };
    let response = super::super::commands::control::execution_cleanup::run(shared, &claimed).await;
    cleanup::respond(pool, &claimed, response).await?;
    cleanup::advance(pool, claimed.id).await?;
    Ok(())
}
