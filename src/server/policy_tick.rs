use super::{
    Arc, AtomicBool, Duration, HealthRegistry, Ordering, POLICY_TICK_ADVISORY_LOCK_ID, PgPool,
    PolicyEngine, cleanup_stale_pending_queue_tmp_files_for_five_min_tick,
    fire_tick_hook_by_name_with_pg, is_five_min_policy_tick, node_registry, policy_tick_logging,
    refresh_memory_health_for_five_min_tick, release_pg_singleton_lock,
    run_leader_epoch_slo_api_friction_kickstart, run_slo_api_friction_aggregation_tick,
    should_run_slo_api_friction_aggregation, stale_sweep_port, try_acquire_pg_singleton_lock,
};
use crate::services::{
    auto_queue::route::hand_off_auto_campaigns_pg,
    discord::health::health_port::{AxisBSite, SlotRowGuard, slot_runtime_health},
    discord::zombie_foreground_release::inflight_episode_lookup_for_tmux_name,
    dispatched_sessions::IdleCleanupScan,
    session_forwarding::ForwardCallerContext,
};

// Keep policy tick events on the server log target.
const LOG_TARGET: &str = "agentdesk::server";
const IDLE_CLEANUP_WORK_TIME: Duration = Duration::from_millis(4800);

struct MaintenanceEpoch<'a> {
    pool: Option<&'a PgPool>,
    cluster_runtime: Option<&'a node_registry::ClusterRuntime>,
    shutdown: Option<&'a AtomicBool>,
    health_registry: Option<Arc<HealthRegistry>>,
    slot_guard: SlotRowGuard,
    config: Arc<crate::config::Config>,
}

enum Work<'a> {
    Slo(&'static str),
    ThirtySeconds,
    Minute,
    FiveMinutes(&'a ForwardCallerContext, &'a mut IdleCleanupScan),
    ReplayCompletions(&'a PgPool),
    ReviewDrift(&'a PgPool),
    Legacy,
}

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
        config,
    };
    let mut logging = policy_tick_logging::TickLogging::default();
    let work = async |work: Work<'_>| match work {
        Work::Slo(reason) => run_slo_api_friction_aggregation_tick(pool, reason).await,
        Work::ThirtySeconds => {
            fire_tick_hook_by_name_with_pg(&engine, pool, &mut logging, "OnTick30s", "30s").await;
        }
        Work::Minute => {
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

async fn run_maintenance_epoch(epoch: MaintenanceEpoch<'_>, mut work: impl AsyncFnMut(Work<'_>)) {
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

        match crate::services::session_cleanup::run_cleanup::drain::replay_pending_run_cleanup_tasks_pg(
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
    idle_cleanup.tick(context, IDLE_CLEANUP_WORK_TIME).await;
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
