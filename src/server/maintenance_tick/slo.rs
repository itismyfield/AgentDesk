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

pub(in crate::server) async fn run_slo_api_friction_aggregation_tick(
    pool: Option<&PgPool>,
    reason: &str,
) {
    tracing::debug!(target: LOG_TARGET, reason, "[policy-tick] running SLO/api-friction aggregation");

    if let Err(error) =
        crate::services::api_friction::process_api_friction_patterns(pool, None, None).await
    {
        tracing::warn!(target: LOG_TARGET,
            reason,
            "[policy-tick] api-friction aggregation failed: {error}"
        );
    }

    // Turn-lifecycle SLO aggregation: compute, persist, and alert on threshold breach.
    let now_ms = chrono::Utc::now().timestamp_millis();
    let aggregates = crate::services::slo::run_aggregation_tick(pool, now_ms).await;
    tracing::debug!(target: LOG_TARGET,
        reason,
        aggregate_count = aggregates.len(),
        "[policy-tick] SLO aggregation completed"
    );
}

pub(super) async fn run_leader_epoch_slo_api_friction_kickstart(pool: Option<&PgPool>) -> bool {
    let advisory_lock = if let Some(pool) = pool {
        match try_acquire_pg_singleton_lock(
            pool,
            POLICY_TICK_ADVISORY_LOCK_ID,
            "policy-tick-leader-epoch",
        )
        .await
        {
            Ok(Some(conn)) => Some(conn),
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
        }
    } else {
        None
    };

    run_slo_api_friction_aggregation_tick(pool, "leader_epoch").await;

    if let Some(conn) = advisory_lock {
        release_pg_singleton_lock(
            conn,
            POLICY_TICK_ADVISORY_LOCK_ID,
            "policy-tick-leader-epoch",
        )
        .await;
    }

    true
}

#[cfg(test)]
mod policy_tick_schedule_tests {
    use super::{is_five_min_policy_tick, should_run_slo_api_friction_aggregation};

    #[test]
    fn slo_api_friction_aggregation_runs_while_leader_epoch_is_pending() {
        assert!(should_run_slo_api_friction_aggregation(0, true));
        assert!(should_run_slo_api_friction_aggregation(1, true));
        assert!(should_run_slo_api_friction_aggregation(9, true));
        assert!(should_run_slo_api_friction_aggregation(10, true));
    }

    #[test]
    fn slo_api_friction_aggregation_falls_back_to_five_min_after_kickstart() {
        assert!(!should_run_slo_api_friction_aggregation(0, false));
        assert!(!should_run_slo_api_friction_aggregation(1, false));
        assert!(!should_run_slo_api_friction_aggregation(9, false));
        assert!(should_run_slo_api_friction_aggregation(10, false));
        assert!(should_run_slo_api_friction_aggregation(20, false));
    }

    #[test]
    fn five_min_policy_tick_runs_on_every_tenth_nonzero_iteration() {
        assert!(!is_five_min_policy_tick(0));
        assert!(!is_five_min_policy_tick(1));
        assert!(!is_five_min_policy_tick(9));
        assert!(is_five_min_policy_tick(10));
        assert!(is_five_min_policy_tick(20));
    }
}
