use chrono::{DateTime, Utc};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;

use crate::services::chat::pg_wakeup::{self, Topic};
use crate::services::chat::status::{
    HealthRegistry,
    routine_ports::{RoutineTarget, build_routine_discord_logger, scheduled_routine_target},
};
use crate::services::routines::discord_port::RoutineBotHttpPort;
use crate::services::routines::run_diagnostics::RunEntryPath;

const TRACING_TARGET: &str = "agentdesk::server";

use crate::services::routines::{
    RoutineScriptLoader, RoutineStore, after_startup_grace, discover_routine_script_refs,
    execute_due_runs, registered_routine_script_refs, unregistered_routine_script_refs,
};

struct Signals {
    wakeup: pg_wakeup::Subscription,
    config: tokio::sync::watch::Receiver<Option<Arc<crate::config::Config>>>,
}
impl Signals {
    fn new(pool: &PgPool) -> Self {
        Self {
            wakeup: pg_wakeup::subscribe(pool, Topic::RoutineDue),
            config: crate::config_live_reload::subscribe(),
        }
    }
    async fn changed(&mut self, deadline: tokio::time::Instant) -> bool {
        tokio::select! {
            () = self.wakeup.changed() => true,
            _ = self.config.changed() => true,
            () = tokio::time::sleep_until(deadline) => false,
        }
    }
}
pub(super) async fn routine_upkeep_loop(
    pg_pool: Arc<PgPool>,
    health_registry: Option<Arc<HealthRegistry>>,
    routines_config: crate::config::RoutinesConfig,
    tick_interval_secs: u64,
) {
    let boot = tokio::time::Instant::now();
    let tick = Duration::from_secs(tick_interval_secs);
    let store = RoutineStore::new_with_timezone_and_checkpoint_limit(
        pg_pool.clone(),
        routines_config.default_timezone.clone(),
        routines_config.max_checkpoint_bytes,
    );
    let mut signals = Signals::new(store.pool());
    let discord_logger = build_routine_discord_logger(pg_pool, health_registry.clone());
    let mut next_stale_scan = boot;
    loop {
        let routines_config = crate::config_live_reload::current()
            .map(|cfg| cfg.routines.clone())
            .unwrap_or_else(|| routines_config.clone());
        if let Err(error) = store.expire_screen_waits(None).await {
            tracing::warn!(target: TRACING_TARGET, %error, "routine screen waits not settled");
        }
        if let Err(error) = store.settle_decision_waits().await {
            tracing::warn!(target: TRACING_TARGET, %error, "routine decision waits not settled");
        }
        if routines_config.max_due_per_tick > 0
            && boot.elapsed() >= Duration::from_secs(routines_config.startup_grace_secs)
            && let Err(error) = store.seed_due_schedules().await
        {
            tracing::warn!(target: TRACING_TARGET, %error, "routine schedule seeding failed");
        }
        match store.recover_stale_running_runs().await {
            Ok(recovered) if !recovered.is_empty() => {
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
        if let Err(error) = store.settle_agent_answers().await {
            tracing::warn!(target: TRACING_TARGET, %error, "routine answer settlement deferred");
        }
        if let Err(error) = discord_logger.settle_answer_failures(&store).await {
            tracing::warn!(target: TRACING_TARGET, %error, "routine answer failure notice deferred");
        }
        if let Err(error) = store.expire_inactive_routines().await {
            tracing::warn!(target: TRACING_TARGET, %error, "routine expiry failed");
        }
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
        let auto_resume_secs = routines_config.failure_pause_auto_resume_secs;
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
        let mut wait = pg_wakeup::FALLBACK;
        let stale_after = positive_seconds(stale_paused_alert_secs);
        let resume_after = positive_seconds(auto_resume_secs);
        match scheduler_deadlines(store.pool(), stale_after, resume_after).await {
            Ok(deadlines) => {
                let now = deadlines.observed_at;
                let grace = Duration::from_secs(routines_config.startup_grace_secs)
                    .saturating_sub(boot.elapsed());
                if !grace.is_zero() {
                    wait = wait.min(grace);
                }
                for due in [deadlines.lease, deadlines.expiry, deadlines.auto_resume]
                    .into_iter()
                    .flatten()
                {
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
        if signals.changed(tokio::time::Instant::now() + wait).await {
            next_stale_scan = tokio::time::Instant::now();
        }
    }
}
pub(super) async fn routine_execution_loop(
    pg_pool: Arc<PgPool>,
    health_registry: Option<Arc<HealthRegistry>>,
    routines_config: crate::config::RoutinesConfig,
    tick_interval_secs: u64,
    cluster: crate::services::cluster::node_registry::ClusterRuntime,
) {
    let routine_script_dirs = routines_config.script_dirs();
    let boot = tokio::time::Instant::now();
    let initial_script_dirs = routine_script_dirs.clone();
    let loader = match tokio::task::spawn_blocking(move || load_registry(&initial_script_dirs))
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
    warn_once_unregistered(pg_pool.as_ref(), &routine_script_dirs).await;
    let tick = Duration::from_secs(tick_interval_secs);
    let store = RoutineStore::new_with_timezone_and_checkpoint_limit(
        pg_pool.clone(),
        routines_config.default_timezone.clone(),
        routines_config.max_checkpoint_bytes,
    );
    let mut signals = Signals::new(store.pool());
    let discord_logger = build_routine_discord_logger(pg_pool, health_registry.clone())
        .with_failure_threshold(routines_config.max_consecutive_failures);
    let bot_http = health_registry
        .as_deref()
        .map(|registry| registry as &dyn RoutineBotHttpPort);
    let mut next_script_check = boot;
    let mut next_claim = boot;
    let mut recent = std::collections::HashMap::new();
    loop {
        let pass_started = tokio::time::Instant::now();
        let routines_config = crate::config_live_reload::current()
            .map(|cfg| cfg.routines.clone())
            .unwrap_or_else(|| routines_config.clone());
        if routines_config.hot_reload && pass_started >= next_script_check {
            next_script_check = reload_scripts(&loader, &routine_script_dirs, tick).await;
        }
        recent.retain(|_, until| *until > pass_started);
        let remaining = routines_config
            .max_due_per_tick
            .saturating_sub(recent.len() as u32);
        if remaining > 0 && pass_started >= next_claim {
            let due_tick = async {
                let (routine_store, node, registry) =
                    (&store, &cluster, health_registry.as_deref());
                let active = &recent;
                let claimed = store.claim_placed_due_runs(remaining, |candidate| async move {
                    if active.contains_key(&candidate.0) {
                        return Ok(false);
                    }
                    Ok(match is_local_routine(routine_store, node, registry, candidate).await {
                        Ok(local) => local,
                        Err(error) => {
                            tracing::warn!(target: TRACING_TARGET, %error, "routine placement proof unavailable");
                            false
                        }
                    })
                }).await?;
                for run in &claimed {
                    recent.insert(run.routine_id.clone(), pass_started + tick);
                }
                Ok(execute_due_runs(
                    &store,
                    &loader,
                    bot_http,
                    Some(&discord_logger),
                    Some(cluster.instance_id()),
                    routines_config.failure_pause_auto_resume_secs > 0,
                    claimed,
                )
                .await)
            };
            match after_startup_grace(boot.elapsed(), routines_config.startup_grace_secs, due_tick)
                .await
            {
                Ok(Some((claimed, outcomes))) => {
                    if !outcomes.is_empty() {
                        tracing::info!(target: TRACING_TARGET, count = outcomes.len(), "routine due tick executed");
                    }
                    if claimed > 0 {
                        continue;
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
        let grace_remaining =
            Duration::from_secs(routines_config.startup_grace_secs).saturating_sub(boot.elapsed());
        match execution_deadline(store.pool()).await {
            Ok((now, Some(due), future)) if routines_config.max_due_per_tick > 0 => {
                let gate = grace_remaining
                    .max(next_claim.saturating_duration_since(tokio::time::Instant::now()));
                let earliest = recent.values().min();
                let now_tick = tokio::time::Instant::now();
                let retry = earliest.map_or(tick, |at| at.saturating_duration_since(now_tick));
                let retry = if gate.is_zero() { retry } else { gate };
                let due_wait = deadline_delay(now, due, retry);
                let next = deadline_delay(now, future.unwrap_or(due), retry);
                wait = wait.min(due_wait.min(next).max(gate));
            }
            Ok(_) if !grace_remaining.is_zero() => wait = wait.min(grace_remaining),
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(target: TRACING_TARGET, %error, "routine due deadline read failed");
                wait = wait.min(tick);
            }
        }
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            tokio::select! {
                _ = signals.changed(deadline) => break,
                () = tokio::time::sleep_until(next_script_check), if routines_config.hot_reload => {
                    next_script_check = reload_scripts(&loader, &routine_script_dirs, tick).await;
                }
            }
        }
    }
}
type ExecutionDeadlines = (DateTime<Utc>, Option<DateTime<Utc>>, Option<DateTime<Utc>>);

pub(super) async fn execution_deadline(pool: &PgPool) -> Result<ExecutionDeadlines, sqlx::Error> {
    sqlx::query_as(
        "WITH due AS NOT MATERIALIZED (
             SELECT next_due_at FROM routines
             WHERE status = 'enabled' AND next_due_at IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM routine_runs rr
                               WHERE rr.routine_id = routines.id AND rr.status = 'running')
               AND (expires_at IS NULL OR expires_at > NOW()))
         SELECT NOW(), LEAST(
                (SELECT rr.updated_at FROM routine_runs rr JOIN routines r ON r.in_flight_run_id=rr.id AND r.id=rr.routine_id
                 WHERE rr.screen_state='ready' AND r.status='paused' AND r.pause_reason='screen'
                   AND (r.expires_at IS NULL OR r.expires_at>clock_timestamp()) ORDER BY rr.updated_at LIMIT 1),
                (SELECT MIN(next_due_at) FROM due)),
                (SELECT MIN(next_due_at) FROM due WHERE next_due_at > NOW())",
    )
    .fetch_one(pool)
    .await
}

pub(super) async fn is_local_routine(
    store: &crate::services::routines::RoutineStore,
    cluster: &crate::services::cluster::node_registry::ClusterRuntime,
    registry: Option<&HealthRegistry>,
    (id, agent, mode, provider): (String, Option<String>, Option<String>, Option<String>),
) -> anyhow::Result<bool> {
    let choice = crate::services::routines::provider_choice::ProviderChoice {
        provider,
        model: None,
    };
    let target = scheduled_routine_target(
        store.pool(),
        registry,
        agent.as_deref(),
        mode.as_deref(),
        &choice,
        (cluster.instance_id(), cluster.is_clustered()),
    )
    .await?;
    Ok(match target {
        RoutineTarget::CallerDefault => cluster.leader_epoch().is_some(),
        RoutineTarget::Node(node) => node == cluster.instance_id(),
        RoutineTarget::Unavailable(reason) => {
            RunEntryPath::Scheduled.record_unavailable(&id, reason);
            false
        }
    })
}

#[derive(sqlx::FromRow)]
struct SchedulerDeadlines {
    observed_at: DateTime<Utc>,
    expiry: Option<DateTime<Utc>>,
    lease: Option<DateTime<Utc>>,
    stale_alert: Option<DateTime<Utc>>,
    stale_paused: bool,
    auto_resume: Option<DateTime<Utc>>,
}

async fn scheduler_deadlines(
    pool: &PgPool,
    stale_paused_after: Option<i64>,
    resume_after: Option<i64>,
) -> anyhow::Result<SchedulerDeadlines> {
    Ok(sqlx::query_as(
        r#"
            SELECT NOW() AS observed_at,
                LEAST((SELECT MIN(screen_expires_at) FROM routine_runs WHERE screen_state IN ('waiting','linked')),
                (SELECT MIN(expires_at) FROM routines
                 WHERE NOT EXISTS (SELECT 1 FROM routine_runs rr
                                   WHERE rr.routine_id = routines.id AND rr.status = 'running')
                 AND status IN ('enabled','paused') AND COALESCE(pause_reason,'') NOT IN ('expired','completed'))) AS expiry,
                (SELECT lease_expires_at FROM routine_runs
                 WHERE status = 'running' AND lease_expires_at IS NOT NULL
                 ORDER BY lease_expires_at LIMIT 1) AS lease,
                (SELECT MIN(updated_at) + ($1::bigint * INTERVAL '1 second')
                 FROM routines WHERE $1 IS NOT NULL AND status = 'paused'
                   AND COALESCE(pause_reason, '') NOT IN ('completed', 'expired', 'decision', 'screen')
                   AND updated_at >= NOW() - ($1::bigint * INTERVAL '1 second')) AS stale_alert,
                EXISTS (SELECT 1 FROM routines WHERE $1 IS NOT NULL AND status = 'paused'
                        AND COALESCE(pause_reason, '') NOT IN ('completed', 'expired', 'decision', 'screen')
                        AND updated_at < NOW() - ($1::bigint * INTERVAL '1 second')) AS stale_paused,
                (SELECT MIN(updated_at) + ($2::bigint * INTERVAL '1 second')
                 FROM routines WHERE $2 IS NOT NULL AND status = 'paused' AND pause_reason = 'failure'
                   AND (expires_at IS NULL OR expires_at > clock_timestamp())
                   AND (schedule IS NOT NULL OR next_due_at IS NOT NULL)) AS auto_resume
            "#,
    )
    .bind(stale_paused_after)
    .bind(resume_after)

    .fetch_one(pool)
    .await?)
}

fn positive_seconds(secs: u64) -> Option<i64> {
    (secs > 0).then(|| i64::try_from(secs).unwrap_or(i64::MAX))
}

fn deadline_delay(now: DateTime<Utc>, due: DateTime<Utc>, retry: Duration) -> Duration {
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

fn load_registry(script_dirs: &[PathBuf]) -> anyhow::Result<(Arc<RoutineScriptLoader>, usize)> {
    let loader = Arc::new(RoutineScriptLoader::new_shared(script_dirs)?);
    let count = loader.load_dirs(script_dirs)?;
    Ok((loader, count))
}

async fn warn_once_unregistered(pg_pool: &PgPool, script_dirs: &[PathBuf]) {
    let registered = match registered_routine_script_refs(pg_pool).await {
        Ok(registered) => registered,
        Err(error) => {
            tracing::debug!(error = %error, "unregistered routine script check skipped");
            return;
        }
    };
    let dirs = script_dirs.to_vec();
    let discovered =
        match tokio::task::spawn_blocking(move || discover_routine_script_refs(&dirs)).await {
            Ok(discovered) => discovered,
            Err(error) => {
                tracing::debug!(error = %error, "unregistered routine script scan failed");
                return;
            }
        };
    let unregistered = unregistered_routine_script_refs(&discovered, &registered);
    if unregistered.is_empty() {
        return;
    }
    tracing::warn!(
        count = unregistered.len(),
        scripts = %unregistered.join(", "),
        dirs = ?script_dirs,
        "routine scripts present in routines.dir but not registered in the routines table; attach them via POST /api/routines or remove the files"
    );
}

async fn reload_scripts(
    script_loader: &Arc<RoutineScriptLoader>,
    routine_script_dirs: &[PathBuf],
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
