pub(super) mod slo;

use super::{
    Arc, AtomicBool, Duration, HealthRegistry, Ordering, PgPool, node_registry,
    release_pg_singleton_lock, stale_sweep_port, try_acquire_pg_singleton_lock,
};
use crate::services::{
    discord::health::health_port::{AxisBSite, SlotRowGuard, slot_runtime_health},
    discord::zombie_foreground_release::inflight_episode_lookup_for_tmux_name,
    dispatched_sessions::IdleCleanupScan,
    session_forwarding::ForwardCallerContext,
};
use slo::{run_leader_epoch_slo_api_friction_kickstart, should_run_slo_api_friction_aggregation};

// Keep policy tick events on the server log target.
pub(super) const LOG_TARGET: &str = "agentdesk::server";
const MEMORY_HEALTH_FIVE_MIN_REASON: &str = "OnTick5min";
const FIVE_MIN_POLICY_TICK_INTERVAL: u64 = 10;
const POLICY_TICK_ADVISORY_LOCK_ID: i64 = 7_801_001;
const IDLE_CLEANUP_WORK_TIME: Duration = Duration::from_millis(4800);

pub(super) struct MaintenanceEpoch<'a> {
    pub(super) pool: Option<&'a PgPool>,
    pub(super) cluster_runtime: Option<&'a node_registry::ClusterRuntime>,
    pub(super) shutdown: Option<&'a AtomicBool>,
    pub(super) health_registry: Option<Arc<HealthRegistry>>,
    pub(super) slot_guard: SlotRowGuard,
    pub(super) config: Arc<crate::config::Config>,
}

pub(super) enum Work<'a> {
    Slo(&'static str),
    ThirtySeconds,
    Minute,
    FiveMinutes(&'a ForwardCallerContext, &'a mut IdleCleanupScan),
    ReplayCompletions(&'a PgPool),
    ReviewDrift(&'a PgPool),
    Legacy,
}

pub(super) async fn run_maintenance_epoch(
    epoch: MaintenanceEpoch<'_>,
    mut work: impl AsyncFnMut(Work<'_>),
) {
    tracing::info!(target: LOG_TARGET, "[policy-tick] 3-tier tick started: 30s / 1min / 5min");

    if !epoch.active(" before leader-epoch kickstart") {
        return;
    }
    let slo_pending = !run_leader_epoch_slo_api_friction_kickstart(epoch.pool).await;
    let mut ticks = tokio::time::interval(Duration::from_secs(30));
    ticks.tick().await;
    let mut state = TickState {
        slo_pending,
        ..TickState::default()
    };
    loop {
        ticks.tick().await;
        if !epoch.run_due(&mut state, &mut work).await {
            break;
        }
    }
}

#[derive(Default)]
struct TickState {
    count: u64,
    slo_pending: bool,
    idle_cleanup: IdleCleanupScan,
}

impl MaintenanceEpoch<'_> {
    fn active(&self, stage: &str) -> bool {
        if self
            .shutdown
            .is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            tracing::info!(target: LOG_TARGET, "[policy-tick] shutdown requested{stage}");
            return false;
        }
        if let Some(runtime) = self.cluster_runtime
            && !runtime.is_leader()
        {
            tracing::warn!(target: LOG_TARGET, instance_id = runtime.instance_id(),
                "[policy-tick] self-fenced{stage} after cluster leadership was lost");
            return false;
        }
        true
    }

    async fn run_due(&self, state: &mut TickState, work: &mut impl AsyncFnMut(Work<'_>)) -> bool {
        state.count += 1;
        let count = state.count;
        if !self.active("") {
            return false;
        }
        let advisory_lock = if let Some(pool) = self.pool {
            match try_acquire_pg_singleton_lock(pool, POLICY_TICK_ADVISORY_LOCK_ID, "policy-tick")
                .await
            {
                Ok(Some(conn)) => Some(conn),
                Ok(None) => {
                    tracing::debug!(target: LOG_TARGET, "[policy-tick] skipped: advisory lock held elsewhere");
                    return true;
                }
                Err(error) => {
                    tracing::warn!(target: LOG_TARGET, "[policy-tick] advisory lock failed: {error}");
                    return true;
                }
            }
        } else {
            None
        };

        if should_run_slo_api_friction_aggregation(count, state.slo_pending) {
            work(Work::Slo(if state.slo_pending {
                "leader_epoch_retry"
            } else {
                "five_min_tick"
            }))
            .await;
            state.slo_pending = false;
        }
        work(Work::ThirtySeconds).await;
        if count % 2 == 0 {
            work(Work::Minute).await;
            if let Some(pool) = self.pool {
                self.reconcile_minute(pool).await;
            }
        }
        if is_five_min_policy_tick(count) {
            let context = ForwardCallerContext {
                pg_pool: self.pool.cloned(),
                config: crate::config_live_reload::current().unwrap_or_else(|| self.config.clone()),
                cluster_instance_id: self
                    .cluster_runtime
                    .map(|runtime| runtime.instance_id().to_owned()),
            };
            work(Work::FiveMinutes(&context, &mut state.idle_cleanup)).await;
            refresh_memory_health_for_five_min_tick().await;
            cleanup_stale_pending_queue_tmp_files_for_five_min_tick().await;
            if let Some(pool) = self.pool {
                work(Work::ReplayCompletions(pool)).await;
                match crate::db::idempotency::gc_expired(pool).await {
                    Ok(0) => {}
                    Ok(deleted) => {
                        tracing::info!(target: LOG_TARGET,
                            deleted,
                            "[policy-tick] idempotency_keys GC swept expired rows"
                        );
                    }
                    Err(error) => {
                        tracing::warn!(target: LOG_TARGET,
                            error = %error,
                            "[policy-tick] idempotency_keys GC failed"
                        );
                    }
                }
                work(Work::ReviewDrift(pool)).await;
                match crate::reconcile::reconcile_dispatch_delivery_events_pg(pool).await {
                    Ok(stats) if stats.touched() => {
                        tracing::warn!(target: LOG_TARGET,
                            mismatch_count = stats.mismatch_count,
                            missing_typed = stats.missing_typed,
                            notified_status_mismatch = stats.notified_status_mismatch,
                            missing_kv_meta = stats.missing_kv_meta,
                            "[policy-tick] dispatch delivery event reconcile found mismatches"
                        );
                    }
                    Ok(_) => {}
                    Err(error) => {
                        tracing::warn!(target: LOG_TARGET,
                            "[policy-tick] dispatch delivery event reconcile failed: {error}"
                        );
                    }
                }
            }

            work(Work::Legacy).await;
        }
        if let Some(conn) = advisory_lock {
            release_pg_singleton_lock(conn, POLICY_TICK_ADVISORY_LOCK_ID, "policy-tick").await;
        }
        true
    }

    async fn reconcile_minute(&self, pool: &PgPool) {
        match crate::services::stale_turn_reconciler::reconcile_stale_turns_pg(
            pool,
            stale_sweep_port(self.health_registry.as_deref()),
            AxisBSite::PolicyTickStaleSweep,
            inflight_episode_lookup_for_tmux_name,
        )
        .await
        {
            Ok(reconciled) if reconciled > 0 => {
                tracing::warn!(target: LOG_TARGET,
                    reconciled,
                    "[policy-tick] reconciled stale busy sessions blocking mailbox injection"
                );
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(target: LOG_TARGET,
                    "[policy-tick] stale busy session reconcile failed: {error}"
                );
            }
        }

        match crate::services::auto_queue::cleanup_tasks::replay_pending_run_cleanup_tasks_pg(
            self.slot_guard,
            slot_runtime_health(self.health_registry.clone()),
            pool,
        )
        .await
        {
            Ok(stats) if stats.touched() => {
                tracing::warn!(target: LOG_TARGET,
                    drained = stats.drained,
                    completed = stats.completed,
                    dead_lettered = stats.dead_lettered,
                    unrecorded_failures = stats.unrecorded_failures,
                    "[policy-tick] replayed auto-queue run cleanup tasks left by an earlier process"
                );
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(target: LOG_TARGET,
                    "[policy-tick] auto-queue run cleanup replay failed: {error}"
                );
            }
        }

        match crate::reconcile::reconcile_auto_queue_pending_delivery_orphans_pg(pool).await {
            Ok(stats) if stats.touched() => {
                tracing::info!(target: LOG_TARGET,
                    candidates = stats.candidates,
                    requeued_notify = stats.requeued_notify,
                    skipped = stats.skipped,
                    "[policy-tick] auto-queue pending delivery orphan reconcile repaired notify rows"
                );
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(target: LOG_TARGET,
                    "[policy-tick] auto-queue pending delivery orphan reconcile failed: {error}"
                );
            }
        }
    }
}

pub(super) async fn run_idle_cleanup(
    context: &ForwardCallerContext,
    idle_cleanup: &mut IdleCleanupScan,
) {
    idle_cleanup.tick(context, IDLE_CLEANUP_WORK_TIME).await;
}

async fn refresh_memory_health_for_five_min_tick() {
    crate::services::memory::refresh_backend_health(MEMORY_HEALTH_FIVE_MIN_REASON).await;
}

async fn cleanup_stale_pending_queue_tmp_files_for_five_min_tick() {
    let result = tokio::task::spawn_blocking(
        crate::services::turn_orchestrator::cleanup_stale_pending_queue_tmp_files_all_tokens,
    )
    .await;
    match result {
        Ok(audits) => {
            let removed_stale = audits
                .iter()
                .filter(|audit| audit.action == "removed_stale")
                .count();
            let remove_failed = audits
                .iter()
                .filter(|audit| audit.action == "remove_failed")
                .count();
            let preserved_active = audits
                .iter()
                .filter(|audit| audit.action == "preserved_active")
                .count();
            if removed_stale > 0 || remove_failed > 0 {
                tracing::warn!(target: LOG_TARGET,
                    scanned_tmp = audits.len(),
                    removed_stale,
                    remove_failed,
                    preserved_active,
                    "[policy-tick] pending_queue tmp cleanup completed"
                );
            } else if preserved_active > 0 {
                tracing::debug!(target: LOG_TARGET,
                    scanned_tmp = audits.len(),
                    preserved_active,
                    "[policy-tick] pending_queue tmp cleanup found only active tmp writes"
                );
            }
        }
        Err(error) => {
            tracing::warn!(target: LOG_TARGET, "[policy-tick] pending_queue tmp cleanup task failed: {error}");
        }
    }
}

fn is_five_min_policy_tick(count: u64) -> bool {
    count != 0 && count % FIVE_MIN_POLICY_TICK_INTERVAL == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn contended_ticks_keep_cadence_and_one_lease_through_legacy_pg() {
        let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let epoch = MaintenanceEpoch {
            pool: Some(&pool),
            cluster_runtime: None,
            shutdown: None,
            health_registry: None,
            slot_guard: crate::services::discord::health::slot_row_host_refusal,
            config: Arc::default(),
        };
        let mut state = TickState::default();
        let scan = std::ptr::from_ref(&state.idle_cleanup);
        for _ in 0..2 {
            let held = try_acquire_pg_singleton_lock(&pool, 7_801_001, "contender")
                .await
                .unwrap()
                .unwrap();
            let mut unexpected = async |_: Work<'_>| -> () { panic!("contended tick ran") };
            for _ in 0..9 {
                assert!(epoch.run_due(&mut state, &mut unexpected).await);
            }
            held.unlock().await.unwrap();
            let mut trace = Vec::new();
            let mut owner = None;
            let mut record = async |work: Work<'_>| {
                let pid: i32 = sqlx::query_scalar("SELECT pid FROM pg_locks WHERE locktype = 'advisory' AND objid = 7801001 AND granted AND database = (SELECT oid FROM pg_database WHERE datname = current_database())")
                    .fetch_one(&pool).await.unwrap();
                assert_eq!(*owner.get_or_insert(pid), pid);
                trace.push(match work {
                    Work::Slo(reason) => reason,
                    Work::ThirtySeconds => "30s",
                    Work::Minute => "60s",
                    Work::FiveMinutes(_, current) => {
                        assert!(std::ptr::eq(scan, current));
                        "300s"
                    }
                    Work::ReplayCompletions(_) => "completions",
                    Work::ReviewDrift(_) => "drift",
                    Work::Legacy => "legacy",
                });
            };
            epoch.run_due(&mut state, &mut record).await;
            assert_eq!(
                trace.join(" "),
                "five_min_tick 30s 60s 300s completions drift legacy"
            );
        }
        pool.close().await;
        db.drop().await;
    }
}
