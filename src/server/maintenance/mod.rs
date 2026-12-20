use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeZone, Utc};
use serde::Serialize;
use sqlx::{PgPool, Row};

mod nightly_replay;
mod storage_jobs;

use super::worker_registry::WorkerExecutionScope;

use self::nightly_replay::TuiONightlyReplayJob;
use self::storage_jobs::{
    FrameEvidencePruneJob, MemoryMementoConsolidationJob, StorageDbRetentionJob,
    StorageHangDumpCleanupJob, StorageTargetSweepJob, StorageTmpPipelineSweepJob,
    StorageWorktreeOrphanSweepJob,
};

type MaintenanceFuture<'a> = Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + 'a>>;
type StoreFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

const EXTRA_STAGGER_PER_JOB: Duration = Duration::from_secs(15);
const MAINTENANCE_IDLE_FALLBACK: Duration = Duration::from_secs(60);

// ── Per-job startup stagger offsets ─────────────────────────────────────────
//
// Every job carries a *base* startup stagger (the second argument to
// `MaintenanceSchedule::every`). On a cold start `startup_stagger_for_index`
// adds `EXTRA_STAGGER_PER_JOB * <registry index>` on top of this base, so the
// two mechanisms compose: the index-based auto-stagger fans the jobs out, and
// the per-job bases below fine-tune the ordering *within* that fan-out. They
// are intentionally NOT folded into the auto-stagger —
// doing so would change the real boot timings. The values here are byte-for-byte
// identical to the historical inline literals; naming them just makes the
// existing schedule self-describing (cf. `REREVIEW_TRANSIENT_DIRTY_RETRY_DELAY`
// in `dispatch_context.rs`).

/// `noop_heartbeat` (registry index 0): a small boot offset so the liveness
/// heartbeat is among the earliest maintenance signals without racing the pool.
const NOOP_HEARTBEAT_STARTUP_STAGGER: Duration = Duration::from_secs(10);

/// `relay_signal_alerter`: offset from the other hourly jobs so they do not
/// race for a connection at boot.
const RELAY_SIGNAL_ALERTER_STARTUP_STAGGER: Duration = Duration::from_secs(30);

/// `storage.cancel_tombstone_prune`: small boot offset so the tombstone prune
/// does not pile on top of the other storage jobs at startup.
const CANCEL_TOMBSTONE_PRUNE_STARTUP_STAGGER: Duration = Duration::from_secs(20);

/// `storage.prompt_manifest_retention`: small startup stagger so the daily
/// retention sweep does not pile on top of the other storage jobs at boot.
const PROMPT_MANIFEST_RETENTION_STARTUP_STAGGER: Duration = Duration::from_secs(45);

#[derive(Clone, Copy, Debug)]
pub(crate) struct MaintenanceSchedule {
    every: Duration,
    startup_stagger: Duration,
}

impl MaintenanceSchedule {
    pub(crate) const fn every(every: Duration, startup_stagger: Duration) -> Self {
        Self {
            every,
            startup_stagger,
        }
    }

    fn every_ms(self) -> i64 {
        duration_millis_i64(self.every)
    }

    fn startup_stagger_ms(self) -> i64 {
        duration_millis_i64(self.startup_stagger)
    }
}

pub(crate) trait MaintenanceJob: Send + Sync {
    fn name(&self) -> &'static str;
    fn schedule(&self) -> MaintenanceSchedule;
    /// Worker-local jobs clean the files of the node they run on; leader jobs act on shared state.
    fn scope(&self) -> WorkerExecutionScope {
        WorkerExecutionScope::LeaderOnly
    }
    fn run<'a>(&'a self, pool: &'a PgPool) -> MaintenanceFuture<'a>;
}

#[derive(Clone)]
pub(crate) struct MaintenanceJobRegistry {
    jobs: Arc<Vec<Arc<dyn MaintenanceJob>>>,
}

impl MaintenanceJobRegistry {
    pub(crate) fn new(jobs: Vec<Arc<dyn MaintenanceJob>>) -> Self {
        Self {
            jobs: Arc::new(jobs),
        }
    }

    fn static_registry() -> Self {
        // Status/registry-only path (never executes the sweep) → default dirs.
        Self::static_registry_with_config(crate::config::PromptManifestRetentionConfig::default())
    }

    fn static_registry_with_config(
        prompt_manifest_retention: crate::config::PromptManifestRetentionConfig,
    ) -> Self {
        Self::new(vec![
            Arc::new(NoopHeartbeatJob),
            Arc::new(RelaySignalAlerterJob),
            Arc::new(CancelTombstonePruneJob),
            Arc::new(PromptManifestRetentionJob::new(prompt_manifest_retention)),
            // Disk-GC and memory jobs implemented in `services::maintenance::jobs::*`;
            // each wrapper's `scope()` picks the leader or the per-node scheduler.
            Arc::new(StorageTargetSweepJob),
            Arc::new(StorageWorktreeOrphanSweepJob),
            Arc::new(StorageTmpPipelineSweepJob),
            Arc::new(StorageHangDumpCleanupJob),
            Arc::new(StorageDbRetentionJob),
            Arc::new(MemoryMementoConsolidationJob),
            Arc::new(DiscordAuditRecoveryJob),
            Arc::new(FrameEvidencePruneJob),
            Arc::new(TuiONightlyReplayJob::configured()),
            Arc::new(CodexFooterQuotaJob),
            Arc::new(CampaignLandNodePruneJob),
        ])
    }

    fn jobs(&self) -> &[Arc<dyn MaintenanceJob>] {
        self.jobs.as_ref().as_slice()
    }

    /// Jobs one scheduler loop runs; each keeps its full-registry index, which sets its boot stagger.
    fn jobs_in(
        &self,
        scope: WorkerExecutionScope,
    ) -> impl Iterator<Item = (usize, &Arc<dyn MaintenanceJob>)> {
        self.jobs
            .iter()
            .enumerate()
            .filter(move |(_, job)| job.scope() == scope)
    }
}

struct CampaignLandNodePruneJob;

impl MaintenanceJob for CampaignLandNodePruneJob {
    fn name(&self) -> &'static str {
        "campaign.land_node_prune"
    }

    fn schedule(&self) -> MaintenanceSchedule {
        MaintenanceSchedule::every(Duration::from_secs(60 * 60), Duration::ZERO)
    }

    fn run<'a>(&'a self, pool: &'a PgPool) -> MaintenanceFuture<'a> {
        Box::pin(async move {
            crate::db::campaigns::land_prune::sweep(pool)
                .await
                .map_err(Into::into)
        })
    }
}

struct DiscordAuditRecoveryJob;

impl MaintenanceJob for DiscordAuditRecoveryJob {
    fn name(&self) -> &'static str {
        "discord.audit_recovery"
    }

    fn schedule(&self) -> MaintenanceSchedule {
        MaintenanceSchedule::every(Duration::from_secs(15), Duration::ZERO)
    }

    fn scope(&self) -> WorkerExecutionScope {
        WorkerExecutionScope::WorkerLocal
    }

    fn run<'a>(&'a self, pool: &'a PgPool) -> MaintenanceFuture<'a> {
        Box::pin(async move {
            let published = crate::db::discord_audit::publish_pending(pool, None).await;
            crate::services::imsg_reply::audit_receipts::flush_originless(pool).await;
            published.map_err(Into::into)
        })
    }
}

struct CodexFooterQuotaJob;

impl MaintenanceJob for CodexFooterQuotaJob {
    fn name(&self) -> &'static str {
        "rate_limit.codex_footer_quota"
    }

    fn schedule(&self) -> MaintenanceSchedule {
        MaintenanceSchedule::every(
            super::rate_limit_sync::backoff::RATE_LIMIT_SYNC_BASE_INTERVAL,
            Duration::ZERO,
        )
    }

    fn scope(&self) -> WorkerExecutionScope {
        WorkerExecutionScope::WorkerLocal
    }

    fn run<'a>(&'a self, pool: &'a PgPool) -> MaintenanceFuture<'a> {
        Box::pin(async move {
            super::rate_limit_profiles::publish_shared_codex_quotas(pool)
                .await
                .map_err(Into::into)
        })
    }
}

struct NoopHeartbeatJob;

impl MaintenanceJob for NoopHeartbeatJob {
    fn name(&self) -> &'static str {
        "maintenance.noop_heartbeat"
    }

    fn schedule(&self) -> MaintenanceSchedule {
        MaintenanceSchedule::every(Duration::from_secs(15 * 60), NOOP_HEARTBEAT_STARTUP_STAGGER)
    }

    fn run<'a>(&'a self, pool: &'a PgPool) -> MaintenanceFuture<'a> {
        Box::pin(async move {
            let _ = pool;
            tracing::info!(job = self.name(), "maintenance noop heartbeat fired");
            Ok(())
        })
    }
}

/// #3561 — hourly relay-loss signal monitor.
///
/// Aggregates the restart-safe `observability_events` stream (relay root-cause
/// counters + offset invariant violations) over the trailing hour and reports
/// every signal whose count crosses the (conservative, config-overridable)
/// threshold as a WARN line plus a `relay_signal_threshold_crossed` event
/// (#5993: no Discord channel, so no configuration can silence it).
struct RelaySignalAlerterJob;

impl MaintenanceJob for RelaySignalAlerterJob {
    fn name(&self) -> &'static str {
        "relay_signal_alerter"
    }

    fn schedule(&self) -> MaintenanceSchedule {
        MaintenanceSchedule::every(
            Duration::from_secs(60 * 60),
            RELAY_SIGNAL_ALERTER_STARTUP_STAGGER,
        )
    }

    fn run<'a>(&'a self, pool: &'a PgPool) -> MaintenanceFuture<'a> {
        Box::pin(async move {
            let crossed =
                crate::services::observability::report_relay_signal_threshold_crossings_pg(pool)
                    .await?;
            tracing::info!(
                job = self.name(),
                signals_over_threshold = crossed,
                "relay signal alerter completed"
            );
            Ok(())
        })
    }
}

/// #1309 — sweep expired `cancel_tombstones` rows every 30 minutes so the
/// table cannot grow without bound when no watcher ever observes the
/// cancel-induced death. The 10-minute TTL × 3 safety margin is generous so
/// repeated PG-enabled idle channels do not retain stale rows.
struct CancelTombstonePruneJob;

impl MaintenanceJob for CancelTombstonePruneJob {
    fn name(&self) -> &'static str {
        "storage.cancel_tombstone_prune"
    }

    fn schedule(&self) -> MaintenanceSchedule {
        MaintenanceSchedule::every(
            Duration::from_secs(30 * 60),
            CANCEL_TOMBSTONE_PRUNE_STARTUP_STAGGER,
        )
    }

    fn run<'a>(&'a self, pool: &'a PgPool) -> MaintenanceFuture<'a> {
        Box::pin(async move {
            let deleted = crate::db::cancel_tombstones::prune_expired_cancel_tombstones(pool)
                .await
                .map_err(|error| anyhow::anyhow!("cancel_tombstone_prune failed: {error}"))?;
            if deleted > 0 {
                tracing::info!(
                    job = self.name(),
                    deleted,
                    "[maintenance] cancel_tombstone_prune removed expired rows"
                );
            }
            Ok(())
        })
    }
}

/// #1699 — daily sweep over `prompt_manifest_layers` to enforce the
/// retention policy from `agentdesk.yaml::prompt_manifest_retention`.
/// Trims `full_content` for rows older than `full_content_days`, preserves
/// `content_sha256` and metadata.
struct PromptManifestRetentionJob {
    config: crate::config::PromptManifestRetentionConfig,
}

impl PromptManifestRetentionJob {
    fn new(config: crate::config::PromptManifestRetentionConfig) -> Self {
        Self { config }
    }
}

impl MaintenanceJob for PromptManifestRetentionJob {
    fn name(&self) -> &'static str {
        "storage.prompt_manifest_retention"
    }

    fn schedule(&self) -> MaintenanceSchedule {
        // Daily cadence with a small startup stagger so it doesn't pile on
        // top of the other storage jobs at boot.
        MaintenanceSchedule::every(
            Duration::from_secs(24 * 60 * 60),
            PROMPT_MANIFEST_RETENTION_STARTUP_STAGGER,
        )
    }

    fn run<'a>(&'a self, pool: &'a PgPool) -> MaintenanceFuture<'a> {
        Box::pin(async move {
            if !self.config.enabled {
                tracing::debug!(
                    job = self.name(),
                    "skipping prompt_manifest_retention (disabled by config)"
                );
                return Ok(());
            }
            let report =
                crate::db::prompt_manifests::apply_retention_policy(pool, &self.config, false)
                    .await
                    .map_err(|error| {
                        anyhow::anyhow!("prompt_manifest_retention failed: {error}")
                    })?;
            if report.trimmed_full_content > 0 {
                tracing::info!(
                    job = self.name(),
                    trimmed = report.trimmed_full_content,
                    horizon_at = ?report.horizon_at,
                    "[maintenance] prompt_manifest_retention trimmed full content"
                );
            }
            Ok(())
        })
    }
}

trait MaintenanceJobStore: Send + Sync {
    fn read<'a>(&'a self, key: &'a str) -> StoreFuture<'a, Option<String>>;
    fn upsert<'a>(&'a self, key: &'a str, value: &'a str) -> StoreFuture<'a, ()>;
}

struct PgMaintenanceJobStore {
    pool: PgPool,
}

impl PgMaintenanceJobStore {
    fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

impl MaintenanceJobStore for PgMaintenanceJobStore {
    fn read<'a>(&'a self, key: &'a str) -> StoreFuture<'a, Option<String>> {
        Box::pin(async move {
            let row = sqlx::query("SELECT value FROM kv_meta WHERE key = $1")
                .bind(key)
                .fetch_optional(&self.pool)
                .await
                .map_err(|error| format!("read maintenance kv_meta {key}: {error}"))?;

            match row {
                Some(row) => row
                    .try_get::<Option<String>, _>("value")
                    .map_err(|error| format!("decode maintenance kv_meta {key}: {error}")),
                None => Ok(None),
            }
        })
    }

    fn upsert<'a>(&'a self, key: &'a str, value: &'a str) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            sqlx::query(
                "INSERT INTO kv_meta (key, value)
                 VALUES ($1, $2)
                 ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
            )
            .bind(key)
            .bind(value)
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(|error| format!("upsert maintenance kv_meta {key}: {error}"))
        })
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MaintenanceJobStatus {
    id: String,
    name: String,
    enabled: bool,
    schedule: MaintenanceScheduleStatus,
    state: MaintenanceJobState,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MaintenanceScheduleStatus {
    kind: &'static str,
    every_ms: i64,
    startup_stagger_ms: i64,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct MaintenanceJobState {
    status: &'static str,
    last_status: String,
    last_run_at_ms: Option<i64>,
    last_run_at: Option<String>,
    next_run_at_ms: Option<i64>,
    next_run_at: Option<String>,
    last_duration_ms: Option<i64>,
    last_error: Option<String>,
    run_count: i64,
    failure_count: i64,
}

pub(crate) async fn scheduler_loop(
    pg_pool: Arc<PgPool>,
    prompt_manifest_retention: crate::config::PromptManifestRetentionConfig,
    scope: WorkerExecutionScope,
) {
    let registry = MaintenanceJobRegistry::static_registry_with_config(prompt_manifest_retention);
    let store: Arc<dyn MaintenanceJobStore> =
        Arc::new(PgMaintenanceJobStore::new(pg_pool.as_ref().clone()));

    tracing::info!(
        scope = scope.as_doc_str(),
        job_count = registry.jobs_in(scope).count(),
        "maintenance scheduler started"
    );
    run_scheduler_loop(
        pg_pool.as_ref().clone(),
        registry,
        scope,
        &crate::services::platform::hostname_short(),
        store,
        None,
    )
    .await;
}

pub(crate) async fn list_job_statuses_pg(pg_pool: PgPool) -> Vec<MaintenanceJobStatus> {
    let store: Arc<dyn MaintenanceJobStore> = Arc::new(PgMaintenanceJobStore::new(pg_pool));
    build_job_statuses(
        &MaintenanceJobRegistry::static_registry(),
        &crate::services::platform::hostname_short(),
        store,
    )
    .await
}

async fn run_scheduler_loop(
    pg_pool: PgPool,
    registry: MaintenanceJobRegistry,
    scope: WorkerExecutionScope,
    node: &str,
    store: Arc<dyn MaintenanceJobStore>,
    max_completed_runs: Option<usize>,
) {
    let mut next_runs = initialize_next_runs(&registry, scope, node, store.clone()).await;
    let mut completed_runs = 0usize;

    loop {
        let now = Utc::now();
        for (index, job) in registry.jobs_in(scope) {
            let job_name = job.name().to_string();
            let next_run = match next_runs.get(&job_name).copied() {
                Some(value) => value,
                None => startup_next_run(job.schedule(), None, now, index),
            };

            if now < next_run {
                continue;
            }

            let record = record_name(job.as_ref(), node);
            run_job_once(pg_pool.clone(), job.clone(), &record, store.clone()).await;
            completed_runs = completed_runs.saturating_add(1);

            let next = add_duration(Utc::now(), job.schedule().every);
            next_runs.insert(job_name, next);
            write_metric_ignore(
                store.as_ref(),
                &kv_key(&record, "next_run_ms"),
                &datetime_to_millis(next).to_string(),
            )
            .await;

            if max_completed_runs.is_some_and(|limit| completed_runs >= limit) {
                return;
            }
        }

        tokio::time::sleep(next_scheduler_delay(
            Utc::now(),
            next_runs.values().copied(),
        ))
        .await;
    }
}

fn next_scheduler_delay(
    now: DateTime<Utc>,
    next_runs: impl Iterator<Item = DateTime<Utc>>,
) -> Duration {
    let fallback = MAINTENANCE_IDLE_FALLBACK;
    next_runs.min().map_or(fallback, |earliest| {
        (earliest - now).to_std().unwrap_or_default().min(fallback)
    })
}

async fn initialize_next_runs(
    registry: &MaintenanceJobRegistry,
    scope: WorkerExecutionScope,
    node: &str,
    store: Arc<dyn MaintenanceJobStore>,
) -> std::collections::HashMap<String, DateTime<Utc>> {
    let now = Utc::now();
    let mut next_runs = std::collections::HashMap::new();

    for (index, job) in registry.jobs_in(scope) {
        let record = record_name(job.as_ref(), node);
        let last_run_ms = read_i64(store.as_ref(), &kv_key(&record, "last_run_ms")).await;
        let last_run = last_run_ms.and_then(datetime_from_millis);
        let next_run = startup_next_run(job.schedule(), last_run, now, index);

        write_metric_ignore(
            store.as_ref(),
            &kv_key(&record, "next_run_ms"),
            &datetime_to_millis(next_run).to_string(),
        )
        .await;
        next_runs.insert(job.name().to_string(), next_run);
    }

    next_runs
}

async fn run_job_once(
    pg_pool: PgPool,
    job: Arc<dyn MaintenanceJob>,
    record: &str,
    store: Arc<dyn MaintenanceJobStore>,
) {
    let started_at = Utc::now();
    let start = Instant::now();
    let job_name = job.name();
    let started_ms = datetime_to_millis(started_at).to_string();

    tracing::info!(
        job = job_name,
        every_ms = job.schedule().every_ms(),
        "maintenance job started"
    );

    write_metric_ignore(store.as_ref(), &kv_key(record, "last_status"), "running").await;
    write_metric_ignore(
        store.as_ref(),
        &kv_key(record, "last_started_ms"),
        &started_ms,
    )
    .await;

    let result = job.run(&pg_pool).await;
    let elapsed = start.elapsed();
    let elapsed_ms = duration_millis_i64(elapsed).to_string();
    let finished_ms = datetime_to_millis(Utc::now()).to_string();

    increment_counter(store.as_ref(), &kv_key(record, "run_count")).await;
    write_metric_ignore(store.as_ref(), &kv_key(record, "last_run_ms"), &finished_ms).await;
    write_metric_ignore(
        store.as_ref(),
        &kv_key(record, "last_duration_ms"),
        &elapsed_ms,
    )
    .await;

    match result {
        Ok(()) => {
            write_metric_ignore(store.as_ref(), &kv_key(record, "last_status"), "ok").await;
            write_metric_ignore(store.as_ref(), &kv_key(record, "last_error"), "").await;
            tracing::info!(
                job = job_name,
                duration_ms = duration_millis_i64(elapsed),
                outcome = "ok",
                "maintenance job completed"
            );
        }
        Err(error) => {
            let message = error.to_string();
            increment_counter(store.as_ref(), &kv_key(record, "failure_count")).await;
            write_metric_ignore(store.as_ref(), &kv_key(record, "last_status"), "error").await;
            write_metric_ignore(store.as_ref(), &kv_key(record, "last_error"), &message).await;
            tracing::warn!(
                job = job_name,
                duration_ms = duration_millis_i64(elapsed),
                outcome = "error",
                error = %message,
                "maintenance job completed"
            );
        }
    }
}

async fn build_job_statuses(
    registry: &MaintenanceJobRegistry,
    node: &str,
    store: Arc<dyn MaintenanceJobStore>,
) -> Vec<MaintenanceJobStatus> {
    let mut statuses = Vec::with_capacity(registry.jobs().len());
    let now = Utc::now();

    for (index, job) in registry.jobs().iter().enumerate() {
        let record = record_name(job.as_ref(), node);
        let last_run_ms = read_i64(store.as_ref(), &kv_key(&record, "last_run_ms")).await;
        let persisted_next_ms = read_i64(store.as_ref(), &kv_key(&record, "next_run_ms")).await;
        let last_duration_ms = read_i64(store.as_ref(), &kv_key(&record, "last_duration_ms")).await;
        let run_count = match read_i64(store.as_ref(), &kv_key(&record, "run_count")).await {
            Some(value) => value,
            None => 0,
        };
        let failure_count = match read_i64(store.as_ref(), &kv_key(&record, "failure_count")).await
        {
            Some(value) => value,
            None => 0,
        };
        let last_status = match read_string(store.as_ref(), &kv_key(&record, "last_status"))
            .await
            .filter(|value| !value.trim().is_empty())
        {
            Some(value) => value,
            None => "never".to_string(),
        };
        let last_error = read_string(store.as_ref(), &kv_key(&record, "last_error"))
            .await
            .filter(|value| !value.trim().is_empty());

        let fallback_next = startup_next_run(
            job.schedule(),
            last_run_ms.and_then(datetime_from_millis),
            now,
            index,
        );
        let next_run_ms = persisted_next_ms.or_else(|| Some(datetime_to_millis(fallback_next)));

        statuses.push(MaintenanceJobStatus {
            id: job.name().to_string(),
            name: job.name().to_string(),
            enabled: true,
            schedule: MaintenanceScheduleStatus {
                kind: "every",
                every_ms: job.schedule().every_ms(),
                startup_stagger_ms: job.schedule().startup_stagger_ms(),
            },
            state: MaintenanceJobState {
                status: "active",
                last_status,
                last_run_at_ms: last_run_ms,
                last_run_at: last_run_ms.and_then(datetime_millis_to_rfc3339),
                next_run_at_ms: next_run_ms,
                next_run_at: next_run_ms.and_then(datetime_millis_to_rfc3339),
                last_duration_ms,
                last_error,
                run_count,
                failure_count,
            },
        });
    }

    statuses
}

async fn read_i64(store: &dyn MaintenanceJobStore, key: &str) -> Option<i64> {
    match store.read(key).await {
        Ok(Some(value)) => value.parse::<i64>().ok(),
        Ok(None) => None,
        Err(error) => {
            tracing::warn!("[maintenance] failed to read {key}: {error}");
            None
        }
    }
}

async fn read_string(store: &dyn MaintenanceJobStore, key: &str) -> Option<String> {
    match store.read(key).await {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!("[maintenance] failed to read {key}: {error}");
            None
        }
    }
}

async fn write_metric_ignore(store: &dyn MaintenanceJobStore, key: &str, value: &str) {
    if let Err(error) = store.upsert(key, value).await {
        tracing::warn!("[maintenance] failed to write {key}: {error}");
    }
}

async fn increment_counter(store: &dyn MaintenanceJobStore, key: &str) {
    let current = match read_i64(store, key).await {
        Some(value) => value,
        None => 0,
    };
    let next = current.saturating_add(1).to_string();
    write_metric_ignore(store, key, &next).await;
}

fn startup_next_run(
    schedule: MaintenanceSchedule,
    last_run: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    index: usize,
) -> DateTime<Utc> {
    if let Some(next_after_last) = last_run.map(|last| add_duration(last, schedule.every)) {
        if next_after_last > now {
            return next_after_last;
        }
    }

    add_duration(
        now,
        startup_stagger_for_index(schedule.startup_stagger, index),
    )
}

fn startup_stagger_for_index(base: Duration, index: usize) -> Duration {
    let index_u32 = match u32::try_from(index) {
        Ok(value) => value,
        Err(_) => u32::MAX,
    };
    base.saturating_add(EXTRA_STAGGER_PER_JOB.saturating_mul(index_u32))
}

fn add_duration(at: DateTime<Utc>, duration: Duration) -> DateTime<Utc> {
    let chrono_duration = chrono::Duration::milliseconds(duration_millis_i64(duration));
    match at.checked_add_signed(chrono_duration) {
        Some(value) => value,
        None => at,
    }
}

fn duration_millis_i64(duration: Duration) -> i64 {
    match i64::try_from(duration.as_millis()) {
        Ok(value) => value,
        Err(_) => i64::MAX,
    }
}

fn datetime_to_millis(value: DateTime<Utc>) -> i64 {
    value.timestamp_millis()
}

fn datetime_from_millis(value: i64) -> Option<DateTime<Utc>> {
    Utc.timestamp_millis_opt(value).single()
}

fn datetime_millis_to_rfc3339(value: i64) -> Option<String> {
    datetime_from_millis(value).map(|datetime| datetime.to_rfc3339())
}

fn kv_key(record: &str, field: &str) -> String {
    format!("maintenance_job:{record}:{field}")
}

/// Leader jobs keep one shared record; a worker-local job has one per node, so nodes never defer each other.
fn record_name(job: &dyn MaintenanceJob, node: &str) -> String {
    match job.scope() {
        WorkerExecutionScope::LeaderOnly => job.name().to_string(),
        WorkerExecutionScope::WorkerLocal => format!("{}:{node}", job.name()),
    }
}

/// Registry-membership assertions. Lives outside the removed SQLite-only gate
/// so the production scheduler is checked in the normal test path.
#[cfg(test)]
mod registry_membership_tests {
    use super::WorkerExecutionScope::{LeaderOnly, WorkerLocal};
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, PoisonError};

    /// The disk-GC / memory maintenance implementations live in
    /// `services::maintenance::jobs::*`; the wrapper structs keep them registered.
    #[test]
    fn static_registry_includes_disk_gc_jobs() {
        let registry = MaintenanceJobRegistry::static_registry();
        let names: Vec<&'static str> = registry.jobs().iter().map(|job| job.name()).collect();
        for expected in [
            "storage.worktree_orphan_sweep",
            "storage.tmp_pipeline_sweep",
            "storage.target_sweep",
            "storage.hang_dump_cleanup",
            "storage.db_retention",
            "storage.frame_evidence_prune",
            "memory.memento_consolidation",
        ] {
            assert!(
                names.contains(&expected),
                "{expected} must be registered on the production \
                 MaintenanceJobRegistry so the disk-GC maintenance jobs \
                 actually run on a scheduler. present jobs: {names:?}"
            );
        }
    }

    /// #3561 — the relay-loss operator monitor must be registered so the
    /// leader scheduler actually evaluates the relay signal thresholds hourly;
    /// otherwise the signal report silently never runs.
    #[test]
    fn static_registry_includes_relay_signal_alerter() {
        let registry = MaintenanceJobRegistry::static_registry();
        let names: Vec<&'static str> = registry.jobs().iter().map(|job| job.name()).collect();
        assert!(
            names.contains(&"relay_signal_alerter"),
            "relay_signal_alerter must be registered so the leader scheduler \
             evaluates relay-loss signal thresholds hourly (#3561). \
             present jobs: {names:?}"
        );
    }

    #[test]
    fn relay_signal_alerter_schedule_is_hourly() {
        let job = RelaySignalAlerterJob;
        assert_eq!(job.name(), "relay_signal_alerter");
        assert_eq!(job.schedule().every_ms(), 60 * 60 * 1_000);
    }

    #[test]
    fn land_pruning_runs_hourly_on_the_leader() {
        let registry = MaintenanceJobRegistry::static_registry();
        let (_, job) = registry
            .jobs_in(LeaderOnly)
            .find(|(_, job)| job.name() == "campaign.land_node_prune")
            .unwrap();
        assert_eq!(job.schedule().every, Duration::from_secs(3600));
    }

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    #[tokio::test]
    async fn tui_o_nightly_replay_logs_daily_summary_and_blocked_line() {
        let registry = MaintenanceJobRegistry::static_registry();
        let (_, registered) = registry
            .jobs_in(WorkerLocal)
            .find(|(_, job)| job.name() == "tui_o_nightly_replay")
            .unwrap();
        assert_eq!(registered.schedule().every, DAY);

        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("workspace");
        let subagents = project.join("session/subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        let assistant = concat!(
            r#"{"type":"assistant","uuid":"row","apiBlockIndex":0,"message":{"id":"msg","content":[{"type":"text","text":"fixture"}]}}"#,
            "\n"
        );
        std::fs::write(project.join("healthy.jsonl"), assistant).unwrap();
        let blocked = subagents.join("blocked.jsonl");
        std::fs::write(&blocked, format!("{assistant}{{broken\n")).unwrap();

        let log = tempfile::NamedTempFile::new().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::INFO)
            .with_writer(Mutex::new(log.reopen().unwrap()))
            .finish();
        crate::logging::test_capture::pin_callsite_interest();
        let guard = tracing::subscriber::set_default(subscriber);
        let job = TuiONightlyReplayJob {
            projects_root: Some(root.path().to_path_buf()),
        };
        let pool = PgPool::connect_lazy("postgres://fixture@127.0.0.1:1/unused").unwrap();
        run_job_once(pool, Arc::new(job), "replay", Arc::<MemoryStore>::default()).await;
        drop(guard);

        let log = std::fs::read_to_string(log.path()).unwrap();
        let lines: Vec<_> = log
            .lines()
            .filter(|line| line.contains("tui_o nightly replay"))
            .collect();
        assert_eq!(lines.len(), 2, "{log}");
        assert!(
            lines[0].contains("INFO")
                && lines[0].ends_with("tui_o nightly replay transcripts=2 blocked=1 halted=0"),
            "{log}"
        );
        assert!(
            lines[1].contains("WARN")
                && lines[1].ends_with(&format!(
                    "tui_o nightly replay blocked path={blocked:?} line=2"
                )),
            "{log}"
        );
    }

    struct ProbeJob(WorkerExecutionScope, AtomicUsize);

    impl MaintenanceJob for ProbeJob {
        fn name(&self) -> &'static str {
            "probe"
        }

        fn schedule(&self) -> MaintenanceSchedule {
            MaintenanceSchedule::every(DAY, Duration::ZERO)
        }

        fn scope(&self) -> WorkerExecutionScope {
            self.0
        }

        fn run<'a>(&'a self, _: &'a sqlx::Pool<sqlx::Postgres>) -> MaintenanceFuture<'a> {
            self.1.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
    }

    #[derive(Default)]
    struct MemoryStore(Mutex<HashMap<String, String>>);

    impl MaintenanceJobStore for MemoryStore {
        fn read<'a>(&'a self, key: &'a str) -> StoreFuture<'a, Option<String>> {
            let rows = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            let value = rows.get(key).cloned();
            Box::pin(async { Ok(value) })
        }

        fn upsert<'a>(&'a self, key: &'a str, value: &'a str) -> StoreFuture<'a, ()> {
            let mut rows = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            rows.insert(key.into(), value.into());
            Box::pin(async { Ok(()) })
        }
    }

    /// Boots one loop on `node` and returns how often the probe has run by the time nothing is due.
    async fn boot(
        job: &Arc<ProbeJob>,
        scope: WorkerExecutionScope,
        node: &str,
        store: &Arc<MemoryStore>,
    ) -> usize {
        let url = "postgres://fixture@127.0.0.1:1/unused";
        let run = run_scheduler_loop(
            sqlx::Pool::<sqlx::Postgres>::connect_lazy(url).unwrap(),
            MaintenanceJobRegistry::new(vec![job.clone()]),
            scope,
            node,
            store.clone(),
            Some(1),
        );
        let _ = tokio::time::timeout(Duration::from_secs(60), run).await;
        job.1.load(Ordering::SeqCst)
    }

    #[test]
    fn maintenance_waits_until_earliest_job_or_slow_clock_check() {
        let now = Utc::now();
        let due = add_duration(now, Duration::from_millis(5_125));
        let later = add_duration(now, Duration::from_secs(30));
        assert_eq!(
            next_scheduler_delay(now, [later, due].into_iter()),
            Duration::from_millis(5_125)
        );
        assert_eq!(
            next_scheduler_delay(now, [add_duration(now, DAY)].into_iter()),
            MAINTENANCE_IDLE_FALLBACK
        );
        assert_eq!(
            next_scheduler_delay(now, std::iter::empty()),
            MAINTENANCE_IDLE_FALLBACK
        );
        assert_eq!(next_scheduler_delay(now, [now].into_iter()), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn a_scheduler_loop_runs_only_the_jobs_of_its_scope() {
        for (job_scope, loop_scope, runs) in [
            (WorkerLocal, WorkerLocal, 1),
            (WorkerLocal, LeaderOnly, 0),
            (LeaderOnly, LeaderOnly, 1),
            (LeaderOnly, WorkerLocal, 0),
        ] {
            let job = Arc::new(ProbeJob(job_scope, AtomicUsize::new(0)));
            let ran = boot(&job, loop_scope, "node-a", &Arc::default()).await;
            assert_eq!(ran, runs, "{job_scope:?} job on the {loop_scope:?} loop");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn one_nodes_run_record_does_not_defer_another_nodes_run() {
        let job = Arc::new(ProbeJob(WorkerLocal, AtomicUsize::new(0)));
        let store = Arc::default();
        for (node, runs) in [("node-a", 1), ("node-b", 2), ("node-a", 2)] {
            assert_eq!(boot(&job, WorkerLocal, node, &store).await, runs, "{node}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_shared_run_record_defers_only_leader_jobs() {
        for (scope, runs) in [(WorkerLocal, 1), (LeaderOnly, 0)] {
            let store = Arc::new(MemoryStore::default());
            let last_run = datetime_to_millis(Utc::now()).to_string();
            let key = "maintenance_job:probe:last_run_ms";
            store.upsert(key, &last_run).await.unwrap();
            let job = Arc::new(ProbeJob(scope, AtomicUsize::new(0)));
            assert_eq!(boot(&job, scope, "node-a", &store).await, runs, "{scope:?}");
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn originless_turn_audit_flushes_without_next_request_pg() {
        use crate::db::imsg_reply::DeliveryAuditEntry;
        use crate::services::discord::runtime_store::runtime_root;
        use crate::services::imsg_reply::audit_receipts::record_originless;

        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::raw_sql(
            "CREATE FUNCTION reject_turn_audit() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 RAISE EXCEPTION 'transient audit insert failure' USING ERRCODE = '40001';
             END; $$;
             CREATE TRIGGER reject_turn_audit BEFORE INSERT ON audit_logs
             FOR EACH ROW WHEN (NEW.action = 'inject') EXECUTE FUNCTION reject_turn_audit();",
        )
        .execute(&pool)
        .await
        .unwrap();
        let entry = DeliveryAuditEntry {
            entity_type: "channel".into(),
            entity_id: "8796001".into(),
            actor: "api:server-admin".into(),
            detail: serde_json::json!({"channel_id": "8796001", "outcome": "injected"}),
        };
        record_originless(&pool, entry).await;
        let receipts = || {
            let store = runtime_root().unwrap().join("turn_delivery_audit");
            std::fs::read_dir(store)
                .into_iter()
                .flatten()
                .flat_map(|db_dir| std::fs::read_dir(db_dir.unwrap().path()).unwrap())
                .map(|receipt| receipt.unwrap().path())
                .collect::<Vec<_>>()
        };
        let pending = receipts();
        assert_eq!(pending.len(), 1, "{pending:?}");
        let audit_id = pending[0].file_stem().unwrap().to_str().unwrap().to_owned();
        sqlx::raw_sql("DROP TRIGGER reject_turn_audit ON audit_logs")
            .execute(&pool)
            .await
            .unwrap();

        for _ in 0..2 {
            let _ = DiscordAuditRecoveryJob.run(&pool).await;
        }

        let audited: Vec<String> = sqlx::query_scalar(
            "SELECT detail->>'audit_id' FROM audit_logs
             WHERE action = 'inject' AND entity_id = '8796001'",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(audited, [audit_id]);
        assert_eq!(receipts(), Vec::<std::path::PathBuf>::new());
        pool.close().await;
        db.drop().await;
    }

    #[test]
    fn only_node_local_file_sweeps_run_outside_the_leader() {
        let registry = MaintenanceJobRegistry::static_registry();
        let local = registry
            .jobs()
            .iter()
            .filter(|job| job.scope() == WorkerLocal);
        assert_eq!(
            local.map(|job| job.name()).collect::<Vec<_>>(),
            [
                "storage.target_sweep",
                "storage.tmp_pipeline_sweep",
                "storage.hang_dump_cleanup",
                "discord.audit_recovery",
                "storage.frame_evidence_prune",
                "tui_o_nightly_replay",
                "rate_limit.codex_footer_quota",
            ]
        );
    }
}
