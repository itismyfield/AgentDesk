use super::{
    Arc, AtomicBool, HealthRegistry, PgPool,
    maintenance_tick::{
        LOG_TARGET, MaintenanceEpoch, Work, run_idle_cleanup, run_maintenance_epoch,
        slo::run_slo_api_friction_aggregation_tick,
    },
    node_registry,
};

pub(super) async fn policy_tick_loop(
    pg_pool: Option<Arc<PgPool>>,
    cluster_runtime: Option<node_registry::ClusterRuntime>,
    shutdown: Option<Arc<AtomicBool>>,
    health_registry: Option<Arc<HealthRegistry>>,
    config: Arc<crate::config::Config>,
) {
    let pool = pg_pool.as_deref();
    let epoch = MaintenanceEpoch {
        pool,
        cluster_runtime: cluster_runtime.as_ref(),
        shutdown: shutdown.as_deref(),
        health_registry,
        config: config.clone(),
    };
    let work = async |work: Work<'_>| match work {
        Work::Slo(reason) => run_slo_api_friction_aggregation_tick(pool, reason).await,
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
        }
        Work::FiveMinutes(context, scan) => run_idle_cleanup(context, scan).await,
    };
    run_maintenance_epoch(epoch, work).await;
}
