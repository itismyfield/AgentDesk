use super::{
    LOG_TARGET, POLICY_TICK_ADVISORY_LOCK_ID, PgPool, is_five_min_policy_tick,
    release_pg_singleton_lock, try_acquire_pg_singleton_lock,
};

pub(super) fn should_run_slo_api_friction_aggregation(
    count: u64,
    leader_epoch_pending: bool,
) -> bool {
    leader_epoch_pending || is_five_min_policy_tick(count)
}

pub(in crate::server) async fn run_slo_api_friction_aggregation_tick(pool: &PgPool, reason: &str) {
    tracing::debug!(target: LOG_TARGET, reason, "[policy-tick] running SLO/api-friction aggregation");

    if let Err(error) =
        crate::services::api_friction::process_api_friction_patterns(Some(pool)).await
    {
        tracing::warn!(target: LOG_TARGET,
            reason,
            "[policy-tick] api-friction aggregation failed: {error}"
        );
    }
}

pub(super) async fn run_leader_epoch_slo_api_friction_kickstart(pool: &PgPool) -> bool {
    let conn = match try_acquire_pg_singleton_lock(
        pool,
        POLICY_TICK_ADVISORY_LOCK_ID,
        "policy-tick-leader-epoch",
    )
    .await
    {
        Ok(Some(conn)) => conn,
        Ok(None) => {
            tracing::debug!(target: LOG_TARGET,
                "[policy-tick] leader-epoch SLO/API-friction kickstart skipped: advisory lock held elsewhere"
            );
            return false;
        }
        Err(error) => {
            tracing::warn!(target: LOG_TARGET, "[policy-tick] leader-epoch advisory lock failed: {error}");
            return false;
        }
    };

    run_slo_api_friction_aggregation_tick(pool, "leader_epoch").await;

    release_pg_singleton_lock(
        conn,
        POLICY_TICK_ADVISORY_LOCK_ID,
        "policy-tick-leader-epoch",
    )
    .await;

    true
}
