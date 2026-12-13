use super::{
    Arc, AtomicBool, HealthRegistry, PgPool, PolicyEngine, fire_tick_hook_by_name_with_pg,
    maintenance_tick::{
        LOG_TARGET, MaintenanceEpoch, Work, run_idle_cleanup, run_maintenance_epoch,
        slo::run_slo_api_friction_aggregation_tick,
    },
    node_registry, policy_tick_logging,
};
use crate::services::{
    auto_queue::route::hand_off_auto_campaigns_pg, dispatched_sessions::IdleCleanupScan,
    session_forwarding::ForwardCallerContext,
};

pub(super) async fn policy_tick_loop(
    engine: PolicyEngine,
    pg_pool: Option<Arc<PgPool>>,
    cluster_runtime: Option<node_registry::ClusterRuntime>,
    shutdown: Option<Arc<AtomicBool>>,
    // `None` only without Discord providers; the cleanup replay then converges its
    // PostgreSQL side and skips the in-memory teardown, as there is no runtime to tear down.
    health_registry: Option<Arc<HealthRegistry>>,
    config: Arc<crate::config::Config>,
) {
    let pool = pg_pool.as_deref().or_else(|| engine.pg_pool());
    let epoch = MaintenanceEpoch {
        pool,
        cluster_runtime: cluster_runtime.as_ref(),
        shutdown: shutdown.as_deref(),
        health_registry,
        slot_guard: engine.slot_row_guard(),
        config: config.clone(),
    };
    let mut logging = policy_tick_logging::TickLogging::default();
    let work = async |work: Work<'_>| match work {
        Work::Slo(reason) => run_slo_api_friction_aggregation_tick(pool, reason).await,
        Work::ThirtySeconds => {
            fire_tick_hook_by_name_with_pg(&engine, pool, &mut logging, "OnTick30s", "30s").await;
        }
        Work::Minute => {
            if let Some(pool) = pool {
                let instance = cluster_runtime
                    .as_ref()
                    .map(|runtime| runtime.instance_id().to_owned());
                if let Err(error) =
                    super::campaign_deploy_checks::tick(pool, config.clone(), instance).await
                {
                    tracing::warn!(target: LOG_TARGET, %error, "[policy-tick] campaign verification failed");
                }
            }
            if let Some(pool) = pool
                && let Err(error) = hand_off_auto_campaigns_pg(pool, &engine).await
            {
                tracing::warn!(target: LOG_TARGET, "[policy-tick] campaign handoff failed: {error}");
            }
            fire_tick_hook_by_name_with_pg(&engine, pool, &mut logging, "OnTick1min", "1min").await;
        }
        Work::FiveMinutes(context, scan) => {
            run_five_min_policy_work(&engine, context, &mut logging, scan).await;
        }
        Work::ReplayCompletions(pool) => {
            crate::dispatch::replay_marked_dispatch_completions_pg(&engine, pool).await;
        }
        Work::ReviewDrift(pool) => {
            match crate::reconcile::reconcile_completed_queue_review_drift_pg(pool, &engine).await {
                Ok(recovered) if recovered > 0 => {
                    tracing::info!(target: LOG_TARGET,
                        recovered,
                        "[policy-tick] completed queue review drift recovered cards"
                    );
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(target: LOG_TARGET,
                        "[policy-tick] completed queue review drift reconcile failed: {error}"
                    );
                }
            }
        }
        Work::Legacy => {
            fire_tick_hook_by_name_with_pg(&engine, pool, &mut logging, "OnTick", "legacy").await;
        }
    };
    run_maintenance_epoch(epoch, work).await;
}

pub(super) async fn run_five_min_policy_work(
    engine: &PolicyEngine,
    context: &ForwardCallerContext,
    tick_logging: &mut policy_tick_logging::TickLogging,
    idle_cleanup: &mut IdleCleanupScan,
) {
    fire_tick_hook_by_name_with_pg(
        engine,
        context.pg_pool.as_ref(),
        tick_logging,
        "OnTick5min",
        "5min",
    )
    .await;
    run_idle_cleanup(context, idle_cleanup).await;
}
