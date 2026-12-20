use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;

use crate::services::discord::health::{
    HealthRegistry, routine_ports::build_routine_discord_logger,
};
use crate::services::discord::pg_wakeup::{self, Topic};
use crate::services::routines::discord_port::RoutineBotHttpPort;

use super::routine_script_audit;

// Preserve the target used by log filters before the loop moved here.
const TRACING_TARGET: &str = "agentdesk::server";

pub(super) async fn routine_runtime_loop(
    pg_pool: Arc<PgPool>,
    health_registry: Option<Arc<HealthRegistry>>,
    routines_config: crate::config::RoutinesConfig,
    tick_interval_secs: u64,
    cluster: crate::services::cluster::node_registry::ClusterRuntime,
    upkeep: bool,
) {
    use crate::services::routines::{RoutineStore, after_startup_grace, execute_due_runs};
    let boot = tokio::time::Instant::now();
    let Some(tick_interval_secs) = std::num::NonZeroU64::new(tick_interval_secs) else {
        tracing::warn!(target: TRACING_TARGET, "routine runtime not started: tick_interval_secs must be greater than zero");
        return;
    };

    let routine_script_dirs = routines_config.script_dirs();
    let script_loader = if upkeep {
        None
    } else {
        let initial_script_dirs = routine_script_dirs.clone();
        match tokio::task::spawn_blocking(move || {
            routine_script_audit::load_registry(&initial_script_dirs)
        })
        .await
        {
            Ok(Ok((loader, count))) => {
                tracing::info!(target: TRACING_TARGET, count, "routine script registry initialized");
                Some(loader)
            }
            Ok(Err(e)) => {
                tracing::warn!(target: TRACING_TARGET, error = %e, "routine runtime not started: script registry initialization failed");
                return;
            }
            Err(e) => {
                tracing::warn!(target: TRACING_TARGET, error = %e, "routine runtime not started: script registry blocking task failed");
                return;
            }
        }
    };

    let store = RoutineStore::new_with_timezone_and_checkpoint_limit(
        pg_pool.clone(),
        routines_config.default_timezone.clone(),
        routines_config.max_checkpoint_bytes,
    );
    if !upkeep
        && cluster.is_clustered()
        && crate::db::postgres::pressure_snapshot(store.pool()).background_budget() < 2
    {
        tracing::warn!(target: TRACING_TARGET, "routine execution needs two background PostgreSQL connections for placement");
    }
    let mut wakeup = pg_wakeup::subscribe(store.pool(), Topic::RoutineDue);
    let mut config_updates = crate::config_live_reload::subscribe();
    if script_loader.is_some() {
        routine_script_audit::warn_once_unregistered(pg_pool.as_ref(), &routine_script_dirs).await;
    }
    let bot_http = health_registry
        .as_deref()
        .map(|registry| registry as &dyn RoutineBotHttpPort);
    let discord_logger = build_routine_discord_logger(pg_pool, health_registry.clone());
    let tick = Duration::from_secs(tick_interval_secs.get());
    let mut next_script_check = tokio::time::Instant::now();
    let mut next_stale_scan = tokio::time::Instant::now();
    let mut next_claim = tokio::time::Instant::now();
    loop {
        let pass_started = tokio::time::Instant::now();
        let routines_config = crate::config_live_reload::current()
            .map(|cfg| cfg.routines.clone())
            .unwrap_or_else(|| routines_config.clone());
        if upkeep {
            if routines_config.max_due_per_tick > 0
                && boot.elapsed() >= Duration::from_secs(routines_config.startup_grace_secs)
                && let Err(error) = store.seed_due_schedules().await
            {
                tracing::warn!(target: TRACING_TARGET, %error, "routine schedule seeding failed");
            }
            match store.recover_stale_running_runs().await {
                Ok(recovered) if !recovered.is_empty() => {
                    for run in &recovered {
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
            if let Err(error) = store.expire_inactive_routines().await {
                tracing::warn!(target: TRACING_TARGET, %error, "routine expiry failed");
            }
        }
        if let Some(loader) = &script_loader
            && routines_config.hot_reload
            && tokio::time::Instant::now() >= next_script_check
        {
            next_script_check = reload_scripts(loader, &routine_script_dirs, tick).await;
        }
        // Paused routines are never claimed, so alert on ones paused past the threshold
        // instead of letting them silently never run again. 0 (the default) disables it.
        let stale_paused_alert_secs = if upkeep {
            routines_config.stale_paused_alert_secs
        } else {
            0
        };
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
        let auto_resume_secs = if upkeep {
            routines_config.failure_pause_auto_resume_secs
        } else {
            0
        };
        let pause_on_terminal_failure = routines_config.failure_pause_auto_resume_secs > 0;
        // Failure alerts are not tied to the pause knob: 0 there still alerts at this streak.
        let max_consecutive_failures = routines_config.max_consecutive_failures;
        if auto_resume_secs > 0 {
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
        if let Some(loader) = &script_loader
            && tokio::time::Instant::now() >= next_claim
        {
            let due_tick = async {
                let (routine_store, node, registry) =
                    (&store, &cluster, health_registry.as_deref());
                if node.is_clustered() {
                    let pressure = crate::db::postgres::pressure_snapshot(store.pool());
                    if pressure
                        .background_budget()
                        .saturating_sub(pressure.in_flight())
                        < 2
                    {
                        return Ok((0, Vec::new()));
                    }
                }
                let claimed = store.claim_placed_due_runs(routines_config.max_due_per_tick, |candidate| async move {
                    Ok(match is_local_routine(routine_store, node, registry, candidate).await {
                        Ok(local) => local,
                        Err(error) => {
                            tracing::warn!(target: TRACING_TARGET, %error, "routine placement proof unavailable");
                            false
                        }
                    })
                }).await?;
                Ok(execute_due_runs(
                    &store,
                    loader,
                    bot_http,
                    Some(&discord_logger),
                    Some(cluster.instance_id()),
                    pause_on_terminal_failure,
                    claimed,
                )
                .await)
            };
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
                    .filter(|_| !upkeep && routines_config.max_due_per_tick > 0)
                {
                    let gate = grace_remaining
                        .max(next_claim.saturating_duration_since(tokio::time::Instant::now()));
                    let retry = if gate.is_zero() { tick } else { gate };
                    wait = wait.min(deadline_delay(deadlines.observed_at, due, retry).max(gate));
                } else if !grace_remaining.is_zero() {
                    wait = wait.min(grace_remaining);
                }
                if upkeep && let Some(due) = deadlines.lease {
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
        if upkeep {
            match store.next_routine_expiry().await {
                Ok(Some(due)) => wait = wait.min(deadline_delay(chrono::Utc::now(), due, tick)),
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(target: TRACING_TARGET, %error, "routine expiry deadline read failed");
                    wait = wait.min(tick);
                }
            }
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
                () = tokio::time::sleep_until(next_script_check), if routines_config.hot_reload && script_loader.is_some() => {
                    if let Some(loader) = &script_loader {
                        next_script_check = reload_scripts(loader, &routine_script_dirs, tick).await;
                    }
                }
            }
        }
    }
}

async fn is_local_routine(
    store: &crate::services::routines::RoutineStore,
    cluster: &crate::services::cluster::node_registry::ClusterRuntime,
    registry: Option<&HealthRegistry>,
    (_, agent, mode): (String, Option<String>, Option<String>),
) -> anyhow::Result<bool> {
    use crate::services::routines::provider_choice::{
        AgentProviderChannels, ProviderChoice, channel_snowflake,
    };
    if !cluster.is_clustered() {
        return Ok(true);
    }
    let Some(agent) = agent.filter(|_| mode.as_deref() != Some("script")) else {
        return Ok(cluster.leader_epoch().is_some());
    };
    let Some(registry) = registry else {
        return Ok(false);
    };
    let channels = match AgentProviderChannels::load(store.pool(), &agent).await {
        Ok(channels) => channels,
        Err(error) => {
            tracing::warn!(%error, "routine placement channel unavailable");
            return Ok(false);
        }
    };
    let Some((route, channel)) = channels
        .route(&agent, &ProviderChoice::default())
        .ok()
        .and_then(|route| channel_snowflake(&route.channel).map(|channel| (route, channel)))
    else {
        return Ok(false);
    };
    let Some(gateway) = crate::services::discord::health::routine_ports::routine_gateway_holder(
        registry,
        store.pool(),
        &route.provider,
        channel,
    )
    .await?
    else {
        return Ok(false);
    };
    Ok(
        crate::services::cluster::intake_router_hook::routine_execution_target(
            store.pool(),
            route.provider.as_str(),
            &channel.to_string(),
            &gateway,
            mode.as_deref() != Some("channel"),
        )
        .await?
        .as_deref()
            == Some(cluster.instance_id()),
    )
}

#[derive(sqlx::FromRow)]
pub(super) struct SchedulerDeadlines {
    observed_at: chrono::DateTime<chrono::Utc>,
    pub(super) due: Option<chrono::DateTime<chrono::Utc>>,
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
                   AND (expires_at IS NULL OR expires_at > clock_timestamp())
                 ORDER BY next_due_at LIMIT 1) AS due,
                (SELECT lease_expires_at FROM routine_runs
                 WHERE status = 'running' AND lease_expires_at IS NOT NULL
                 ORDER BY lease_expires_at LIMIT 1) AS lease,
                (SELECT MIN(updated_at) + ($1::bigint * INTERVAL '1 second')
                 FROM routines WHERE $1 IS NOT NULL AND status = 'paused'
                   AND COALESCE(pause_reason, '') NOT IN ('completed', 'expired')
                   AND updated_at >= $3::timestamptz - ($1::bigint * INTERVAL '1 second')) AS stale_alert,
                EXISTS (SELECT 1 FROM routines WHERE $1 IS NOT NULL AND status = 'paused'
                        AND COALESCE(pause_reason, '') NOT IN ('completed', 'expired')
                        AND updated_at < $3::timestamptz - ($1::bigint * INTERVAL '1 second')) AS stale_paused,
                (SELECT MIN(updated_at) + ($2::bigint * INTERVAL '1 second')
                 FROM routines WHERE $2 IS NOT NULL AND status = 'paused' AND pause_reason = 'failure'
                   AND (expires_at IS NULL OR expires_at > clock_timestamp())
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
