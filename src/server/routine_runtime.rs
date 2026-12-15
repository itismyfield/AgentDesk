use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;

use crate::services::discord::health::HealthRegistry;
use crate::services::discord::pg_wakeup::{self, Topic};

use super::{routine_script_audit, routine_services};

// Preserve the target used by log filters before the loop moved here.
const TRACING_TARGET: &str = "agentdesk::server";

pub(super) async fn routine_runtime_loop(
    pg_pool: Arc<PgPool>,
    health_registry: Option<Arc<HealthRegistry>>,
    routines_config: crate::config::RoutinesConfig,
    tick_interval_secs: u64,
    instance_id: &str,
    lease_ttl_secs: u64,
) {
    use crate::services::routines::{
        DueTickOptions, RoutineAction, RoutineStore, after_startup_grace, poll_agent_turns,
        run_due_tick,
    };
    let boot = tokio::time::Instant::now();
    let Some(tick_interval_secs) = std::num::NonZeroU64::new(tick_interval_secs) else {
        tracing::warn!(target: TRACING_TARGET, "routine runtime not started: tick_interval_secs must be greater than zero");
        return;
    };

    let _routine_action_validator: fn(serde_json::Value) -> anyhow::Result<RoutineAction> =
        crate::services::routines::validate_routine_action;

    let routine_script_dirs = routines_config.script_dirs();
    let initial_script_dirs = routine_script_dirs.clone();
    let script_loader = match tokio::task::spawn_blocking(move || {
        routine_script_audit::load_registry(&initial_script_dirs)
    })
    .await
    {
        Ok(Ok((loader, count))) => {
            tracing::info!(target: TRACING_TARGET, count, "routine script registry initialized");
            loader
        }
        Ok(Err(e)) => {
            tracing::warn!(target: TRACING_TARGET, error = %e, "routine runtime not started: script registry initialization failed");
            return;
        }
        Err(e) => {
            tracing::warn!(target: TRACING_TARGET, error = %e, "routine runtime not started: script registry blocking task failed");
            return;
        }
    };

    let store = RoutineStore::new_with_timezone_and_checkpoint_limit(
        pg_pool.clone(),
        routines_config.default_timezone.clone(),
        routines_config.max_checkpoint_bytes,
    )
    .with_claim_node(Some(instance_id), lease_ttl_secs);
    let mut wakeup = pg_wakeup::subscribe(store.pool(), Topic::RoutineDue);
    let mut config_updates = crate::config_live_reload::subscribe();
    routine_script_audit::warn_once_unregistered(pg_pool.as_ref(), &routine_script_dirs).await;
    let (discord_logger, agent_executor) =
        routine_services::runtime_services(pg_pool, health_registry, &routines_config);
    match agent_executor.recover_stale_running_runs(&store).await {
        Ok(recovered) if !recovered.is_empty() => {
            for run in &recovered {
                // Reap owned orphaned fresh sessions before they look like abrupt exits.
                agent_executor
                    .teardown_recovered_fresh_session(&store, run)
                    .await;
                discord_logger.log_recovery(&store, run).await;
            }
            tracing::info!(
                target: TRACING_TARGET,
                recovered = recovered.len(),
                "routine boot recovery: stale runs marked interrupted"
            )
        }
        Ok(_) => {}
        Err(e) => {
            tracing::warn!(target: TRACING_TARGET, error = %e, "routine boot recovery failed")
        }
    }
    let tick = Duration::from_secs(tick_interval_secs.get());
    let mut next_script_check = tokio::time::Instant::now();
    let mut next_stale_scan = tokio::time::Instant::now();
    let mut next_claim = tokio::time::Instant::now();
    loop {
        let pass_started = tokio::time::Instant::now();
        // Per-tick tunables follow the live config; boot-bound values (script dirs, store
        // limits, agent timeout) keep their startup values in the objects built above.
        let routines_config = crate::config_live_reload::current()
            .map(|cfg| cfg.routines.clone())
            .unwrap_or_else(|| routines_config.clone());
        match agent_executor.recover_stale_running_runs(&store).await {
            Ok(recovered) if !recovered.is_empty() => {
                for run in &recovered {
                    // No fresh-session reap here: a concurrent re-claim can reuse the same tmux
                    // name, so the reap would race a live turn. Idle-kill collects any orphan.
                    discord_logger.log_recovery(&store, run).await;
                }
                tracing::info!(
                    target: TRACING_TARGET,
                    recovered = recovered.len(),
                    "routine periodic recovery: expired-lease runs marked interrupted"
                )
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(target: TRACING_TARGET, error = %e, "routine periodic recovery failed")
            }
        }
        if routines_config.hot_reload && tokio::time::Instant::now() >= next_script_check {
            next_script_check = reload_scripts(&script_loader, &routine_script_dirs, tick).await;
        }
        // Paused routines are never claimed, so alert on ones paused past the threshold
        // instead of letting them silently never run again. 0 (the default) disables it.
        let stale_paused_alert_secs = routines_config.stale_paused_alert_secs;
        if stale_paused_alert_secs > 0 && tokio::time::Instant::now() >= next_stale_scan {
            next_stale_scan = tokio::time::Instant::now()
                + paused_alert_interval(routines_config.stale_paused_alert_ttl_secs, tick);
            let now = chrono::Utc::now();
            let cutoff = now - chrono::Duration::seconds(stale_paused_alert_secs as i64);
            match store.list_stale_paused_routines(cutoff).await {
                Ok(stale) => {
                    for routine in &stale {
                        let paused_for_secs = (now - routine.updated_at).num_seconds().max(0);
                        if paused_for_secs >= stale_paused_alert_secs as i64 {
                            discord_logger
                                .log_stale_paused(
                                    &store,
                                    routine,
                                    paused_for_secs,
                                    routines_config.stale_paused_alert_ttl_secs as i64,
                                )
                                .await;
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(target: TRACING_TARGET, error = %error, "routine stale-paused scan failed")
                }
            }
        }
        // Opt-in auto-resume, only for `pause_reason = 'failure'` routines; 0 (the default)
        // disables it, e.g. 3600 resumes after a 1-hour backoff.
        let auto_resume_secs = routines_config.failure_pause_auto_resume_secs;
        let pause_on_terminal_failure = routines_config.failure_pause_auto_resume_secs > 0;
        // Failure alerts are not tied to the pause knob: 0 there still alerts at this streak.
        let max_consecutive_failures = routines_config.max_consecutive_failures;
        if pause_on_terminal_failure {
            let now = chrono::Utc::now();
            let cutoff = now - chrono::Duration::seconds(auto_resume_secs as i64);
            match store.list_failure_paused_routines(cutoff).await {
                Ok(candidates) => {
                    for routine in &candidates {
                        match store
                            .auto_resume_failure_paused_routine(&routine.id, cutoff)
                            .await
                        {
                            Ok(true) => {
                                tracing::info!(
                                    target: TRACING_TARGET,
                                    routine_id = %routine.id,
                                    routine_name = %routine.name,
                                    "auto-resumed failure-paused routine"
                                );
                            }
                            Ok(false) => {
                                tracing::debug!(
                                    target: TRACING_TARGET,
                                    routine_id = %routine.id,
                                    "auto-resume: routine no longer eligible (already resumed or re-paused)"
                                );
                            }
                            Err(error) => {
                                tracing::warn!(
                                    target: TRACING_TARGET,
                                    routine_id = %routine.id,
                                    error = %error,
                                    "auto-resume failure-paused routine failed"
                                );
                            }
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(target: TRACING_TARGET, error = %error, "routine auto-resume scan failed")
                }
            }
        }
        match poll_agent_turns(
            &store,
            &agent_executor,
            routines_config.max_agent_polls_per_tick,
            pause_on_terminal_failure,
        )
        .await
        {
            Ok(outcomes) if !outcomes.is_empty() => {
                for outcome in &outcomes {
                    discord_logger.log_run_outcome(&store, outcome).await;
                    discord_logger
                        .alert_consecutive_failures(&store, outcome, max_consecutive_failures)
                        .await;
                }
                tracing::info!(target: TRACING_TARGET, count = outcomes.len(), "routine agent turns completed")
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(target: TRACING_TARGET, error = %e, "routine agent turn polling failed")
            }
        }
        if tokio::time::Instant::now() >= next_claim {
            let due_tick = run_due_tick(
                &store,
                &script_loader,
                &routine_script_dirs,
                Some(&agent_executor),
                Some(&discord_logger),
                DueTickOptions {
                    max_due_per_tick: routines_config.max_due_per_tick,
                    instance_id: Some(instance_id),
                },
                pause_on_terminal_failure,
            );
            match after_startup_grace(boot.elapsed(), routines_config.startup_grace_secs, due_tick)
                .await
            {
                Ok(Some((claimed, outcomes))) => {
                    if claimed != 0 {
                        next_claim = pass_started + tick;
                    }
                    for outcome in &outcomes {
                        discord_logger
                            .alert_consecutive_failures(&store, outcome, max_consecutive_failures)
                            .await;
                    }
                    if !outcomes.is_empty() {
                        tracing::info!(target: TRACING_TARGET, count = outcomes.len(), "routine due tick executed");
                    }
                }
                Ok(None) => {
                    tracing::debug!(target: TRACING_TARGET, "routine due tick held by startup grace");
                }
                Err(e) => {
                    next_claim = tokio::time::Instant::now() + tick;
                    tracing::warn!(target: TRACING_TARGET, error = %e, "routine due tick failed");
                }
            }
        }
        let mut wait = pg_wakeup::FALLBACK;
        let stale_after = positive_seconds(stale_paused_alert_secs);
        let resume_after = positive_seconds(auto_resume_secs);
        match scheduler_deadlines(store.pool(), stale_after, resume_after).await {
            Ok(deadlines) => {
                let now = chrono::Utc::now();
                let grace_remaining = Duration::from_secs(routines_config.startup_grace_secs)
                    .saturating_sub(boot.elapsed());
                if let Some(due) = deadlines
                    .due
                    .filter(|_| routines_config.max_due_per_tick > 0)
                {
                    let gate = grace_remaining
                        .max(next_claim.saturating_duration_since(tokio::time::Instant::now()));
                    let retry = if gate.is_zero() { tick } else { gate };
                    wait = wait.min(deadline_delay(deadlines.observed_at, due, retry).max(gate));
                } else if !grace_remaining.is_zero() {
                    wait = wait.min(grace_remaining);
                }
                if deadlines.active_agent {
                    wait = wait.min(
                        (pass_started + tick)
                            .saturating_duration_since(tokio::time::Instant::now()),
                    );
                }
                for due in [deadlines.retry, deadlines.lease].into_iter().flatten() {
                    wait = wait.min(deadline_delay(deadlines.observed_at, due, tick));
                }
                if let Some(due) = deadlines.auto_resume {
                    wait = wait.min(deadline_delay(now, due, tick));
                }
                if stale_after.is_some() {
                    let future_scan = deadlines
                        .stale_alert
                        .map_or(pg_wakeup::FALLBACK, |due| deadline_delay(now, due, tick));
                    let future_scan = tokio::time::Instant::now() + future_scan;
                    next_stale_scan = if deadlines.stale_paused {
                        next_stale_scan.min(future_scan)
                    } else {
                        future_scan
                    };
                }
            }
            Err(error) => {
                tracing::warn!(target: TRACING_TARGET, %error, "routine scheduler deadline read failed");
                wait = wait.min(tick);
            }
        }
        if stale_after.is_some() {
            wait = wait.min(next_stale_scan.saturating_duration_since(tokio::time::Instant::now()));
        }
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            tokio::select! {
                () = wakeup.changed() => {
                    next_stale_scan = tokio::time::Instant::now();
                    break;
                }
                _ = config_updates.changed() => {
                    next_stale_scan = tokio::time::Instant::now();
                    break;
                }
                () = tokio::time::sleep_until(deadline) => break,
                () = tokio::time::sleep_until(next_script_check), if routines_config.hot_reload => {
                    next_script_check = reload_scripts(&script_loader, &routine_script_dirs, tick).await;
                }
            }
        }
    }
}

#[derive(sqlx::FromRow)]
pub(super) struct SchedulerDeadlines {
    observed_at: chrono::DateTime<chrono::Utc>,
    pub(super) due: Option<chrono::DateTime<chrono::Utc>>,
    active_agent: bool,
    retry: Option<chrono::DateTime<chrono::Utc>>,
    lease: Option<chrono::DateTime<chrono::Utc>>,
    stale_alert: Option<chrono::DateTime<chrono::Utc>>,
    stale_paused: bool,
    auto_resume: Option<chrono::DateTime<chrono::Utc>>,
}

pub(super) async fn scheduler_deadlines(
    pool: &PgPool,
    stale_paused_after: Option<i64>,
    resume_after: Option<i64>,
) -> anyhow::Result<SchedulerDeadlines> {
    Ok(sqlx::query_as(
        r#"
            SELECT NOW() AS observed_at,
                (SELECT next_due_at FROM routines
                 WHERE status = 'enabled' AND next_due_at IS NOT NULL AND in_flight_run_id IS NULL
                 ORDER BY next_due_at LIMIT 1) AS due,
                EXISTS (SELECT 1 FROM routine_runs
                        WHERE status = 'running' AND action = 'agent'
                          AND result_json->>'owner_recovering' IS DISTINCT FROM 'true'
                          AND (turn_id IS NOT NULL OR next_retry_at IS NOT NULL)) AS active_agent,
                (SELECT MIN(next_retry_at) FROM routine_runs
                 WHERE status = 'running' AND action = 'agent'
                   AND result_json->>'owner_recovering' IS DISTINCT FROM 'true') AS retry,
                (SELECT lease_expires_at FROM routine_runs
                 WHERE status = 'running' AND lease_expires_at IS NOT NULL
                 ORDER BY lease_expires_at LIMIT 1) AS lease,
                (SELECT MIN(updated_at) + ($1::bigint * INTERVAL '1 second')
                 FROM routines WHERE $1 IS NOT NULL AND status = 'paused'
                   AND updated_at >= $3::timestamptz - ($1::bigint * INTERVAL '1 second')) AS stale_alert,
                EXISTS (SELECT 1 FROM routines WHERE $1 IS NOT NULL AND status = 'paused'
                        AND updated_at < $3::timestamptz - ($1::bigint * INTERVAL '1 second')) AS stale_paused,
                (SELECT MIN(updated_at) + ($2::bigint * INTERVAL '1 second')
                 FROM routines WHERE $2 IS NOT NULL AND status = 'paused' AND pause_reason = 'failure'
                   AND (schedule IS NOT NULL OR next_due_at IS NOT NULL)) AS auto_resume
            "#,
    )
    .bind(stale_paused_after)
    .bind(resume_after)
    .bind(chrono::Utc::now())
    .fetch_one(pool)
    .await?)
}

fn positive_seconds(secs: u64) -> Option<i64> {
    (secs > 0).then(|| i64::try_from(secs).unwrap_or(i64::MAX))
}

fn deadline_delay(
    now: chrono::DateTime<chrono::Utc>,
    due: chrono::DateTime<chrono::Utc>,
    retry: Duration,
) -> Duration {
    match (due - now).to_std() {
        Ok(delay) if !delay.is_zero() => delay,
        _ => retry,
    }
}

fn paused_alert_interval(ttl_secs: u64, tick: Duration) -> Duration {
    Duration::from_secs(ttl_secs)
        .min(pg_wakeup::FALLBACK)
        .max(tick.min(pg_wakeup::FALLBACK))
}

async fn reload_scripts(
    script_loader: &Arc<crate::services::routines::RoutineScriptLoader>,
    routine_script_dirs: &[std::path::PathBuf],
    tick: Duration,
) -> tokio::time::Instant {
    let reload_dirs = routine_script_dirs.to_vec();
    let loader = Arc::clone(script_loader);
    match tokio::task::spawn_blocking(move || loader.load_dirs(&reload_dirs)).await {
        Ok(Ok(count)) if count > 0 => {
            tracing::debug!(target: TRACING_TARGET, count, "routine script registry hot-reload pass complete")
        }
        Ok(Ok(_)) => {}
        Ok(Err(e)) => {
            tracing::warn!(target: TRACING_TARGET, error = %e, "routine script registry hot-reload failed")
        }
        Err(e) => tracing::warn!(
            target: TRACING_TARGET,
            error = %e,
            "routine script registry hot-reload blocking task failed"
        ),
    }
    tokio::time::Instant::now() + tick
}
