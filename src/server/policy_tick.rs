use super::{
    Arc, AtomicBool, Duration, HealthRegistry, Ordering, POLICY_TICK_ADVISORY_LOCK_ID, PgPool,
    PolicyEngine, cleanup_stale_pending_queue_tmp_files_for_five_min_tick,
    fire_tick_hook_by_name_with_pg, is_five_min_policy_tick, node_registry, policy_tick_logging,
    refresh_memory_health_for_five_min_tick, release_pg_singleton_lock,
    run_leader_epoch_slo_api_friction_kickstart, run_slo_api_friction_aggregation_tick,
    should_run_slo_api_friction_aggregation, stale_sweep_port, try_acquire_pg_singleton_lock,
};
use crate::services::{
    dispatched_sessions::IdleCleanupScan, session_forwarding::ForwardCallerContext,
};

// Keep policy tick events on the server log target.
const LOG_TARGET: &str = "agentdesk::server";
const IDLE_CLEANUP_WORK_TIME: Duration = Duration::from_millis(4800);

/// Fires OnTick30s each tick, OnTick1min every 2nd and OnTick5min every 10th, but a tick that
/// misses the advisory lock skips all three. Tiers run in turn: a slow one delays the next tick.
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
    tracing::info!(target: LOG_TARGET, "[policy-tick] 3-tier tick started: 30s / 1min / 5min");

    let mut count = 0u64;
    let mut tick_logging = policy_tick_logging::TickLogging::default();
    let mut idle_cleanup = IdleCleanupScan::default();
    let mut leader_epoch_slo_api_friction_pending = true;

    if shutdown
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::Acquire))
    {
        tracing::info!(target: LOG_TARGET, "[policy-tick] shutdown requested before leader-epoch kickstart");
        return;
    }

    if let Some(runtime) = cluster_runtime.as_ref()
        && !runtime.is_leader()
    {
        tracing::warn!(target: LOG_TARGET,
            instance_id = runtime.instance_id(),
            "[policy-tick] self-fenced before leader-epoch kickstart after cluster leadership was lost"
        );
        return;
    }

    if should_run_slo_api_friction_aggregation(count, leader_epoch_slo_api_friction_pending)
        && run_leader_epoch_slo_api_friction_kickstart(&engine, pg_pool.as_deref()).await
    {
        leader_epoch_slo_api_friction_pending = false;
    }

    let mut interval_30s = tokio::time::interval(Duration::from_secs(30));

    // Skip the immediate first tick.
    interval_30s.tick().await;

    loop {
        interval_30s.tick().await;
        count += 1;

        if shutdown
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            tracing::info!(target: LOG_TARGET, "[policy-tick] shutdown requested");
            break;
        }

        if let Some(runtime) = cluster_runtime.as_ref()
            && !runtime.is_leader()
        {
            tracing::warn!(target: LOG_TARGET,
                instance_id = runtime.instance_id(),
                "[policy-tick] self-fenced after cluster leadership was lost"
            );
            break;
        }

        let advisory_lock = if let Some(pool) = pg_pool.as_deref().or_else(|| engine.pg_pool()) {
            match try_acquire_pg_singleton_lock(pool, POLICY_TICK_ADVISORY_LOCK_ID, "policy-tick")
                .await
            {
                Ok(Some(conn)) => Some(conn),
                Ok(None) => {
                    tracing::debug!(target: LOG_TARGET, "[policy-tick] skipped: advisory lock held elsewhere");
                    continue;
                }
                Err(error) => {
                    tracing::warn!(target: LOG_TARGET, "[policy-tick] advisory lock failed: {error}");
                    continue;
                }
            }
        } else {
            None
        };

        let ran_slo_api_friction_this_tick = if should_run_slo_api_friction_aggregation(
            count,
            leader_epoch_slo_api_friction_pending,
        ) {
            let reason = if leader_epoch_slo_api_friction_pending {
                "leader_epoch_retry"
            } else {
                "five_min_tick"
            };
            run_slo_api_friction_aggregation_tick(&engine, pg_pool.as_deref(), reason).await;
            leader_epoch_slo_api_friction_pending = false;
            true
        } else {
            false
        };

        // ── 30s tier: every tick ── (#134: fire by name for dynamic hook binding)
        fire_tick_hook_by_name_with_pg(
            &engine,
            pg_pool.as_deref(),
            &mut tick_logging,
            "OnTick30s",
            "30s",
        )
        .await;

        // ── 1min tier: every 2nd tick (60s) ──
        if count % 2 == 0 {
            // Before OnTick1min, so the auto-queue tick sees what was just handed off.
            if let Some(pool) = pg_pool.as_deref().or_else(|| engine.pg_pool())
                && let Err(error) =
                    crate::services::auto_queue::route::hand_off_auto_campaigns_pg(pool, &engine)
                        .await
            {
                tracing::warn!(target: LOG_TARGET, "[policy-tick] campaign handoff failed: {error}");
            }
            fire_tick_hook_by_name_with_pg(
                &engine,
                pg_pool.as_deref(),
                &mut tick_logging,
                "OnTick1min",
                "1min",
            )
            .await;
            if let Some(pool) = pg_pool.as_deref().or_else(|| engine.pg_pool()) {
                match crate::services::stale_turn_reconciler::reconcile_stale_turns_pg(
                    pool,
                    stale_sweep_port(health_registry.as_deref()),
                    crate::services::discord::health::health_port::AxisBSite::PolicyTickStaleSweep,
                    crate::services::discord::zombie_foreground_release::inflight_episode_lookup_for_tmux_name,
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

                // Resume post-commit cleanup a previous process left owed; this is how a
                // restarted process converges residual provider sessions and slot tokens.
                match crate::services::auto_queue::cleanup_tasks::replay_pending_run_cleanup_tasks_pg(
                    engine.slot_row_guard(),
                    crate::services::discord::health::health_port::slot_runtime_health(
                        health_registry.clone(),
                    ),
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

                match crate::reconcile::reconcile_auto_queue_pending_delivery_orphans_pg(pool).await
                {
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

        // ── 5min tier: every 10th tick (300s) ──
        if is_five_min_policy_tick(count) {
            let context = ForwardCallerContext {
                pg_pool: pg_pool.as_deref().or_else(|| engine.pg_pool()).cloned(),
                config: crate::config_live_reload::current().unwrap_or_else(|| config.clone()),
                cluster_instance_id: cluster_runtime
                    .as_ref()
                    .map(|runtime| runtime.instance_id().to_owned()),
            };
            run_five_min_policy_work(&engine, &context, &mut tick_logging, &mut idle_cleanup).await;
            refresh_memory_health_for_five_min_tick().await;
            cleanup_stale_pending_queue_tmp_files_for_five_min_tick().await;
            if let Some(pool) = pg_pool.as_deref().or_else(|| engine.pg_pool()) {
                crate::dispatch::replay_marked_dispatch_completions_pg(&engine, pool).await;
                // Keep idempotency_keys bounded (24h TTL).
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
            }
            if !ran_slo_api_friction_this_tick {
                run_slo_api_friction_aggregation_tick(&engine, pg_pool.as_deref(), "five_min_tick")
                    .await;
            }
            let slo_pool = pg_pool.as_deref().or_else(|| engine.pg_pool());
            if let Some(pool) = slo_pool {
                match crate::reconcile::reconcile_completed_queue_review_drift_pg(pool, &engine)
                    .await
                {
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

            // Also fire legacy OnTick for backward compat
            fire_tick_hook_by_name_with_pg(
                &engine,
                pg_pool.as_deref(),
                &mut tick_logging,
                "OnTick",
                "legacy",
            )
            .await;
        }

        if let Some(conn) = advisory_lock {
            release_pg_singleton_lock(conn, POLICY_TICK_ADVISORY_LOCK_ID, "policy-tick").await;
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
