use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeZone, Utc};
use serde::Serialize;
use sqlx::PgPool;

mod nightly_replay;

use super::worker_registry::WorkerExecutionScope::{self, LeaderOnly, WorkerLocal};
use crate::services::maintenance::jobs;

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const EXTRA_STAGGER_PER_JOB: Duration = Duration::from_secs(15);
const MAINTENANCE_IDLE_FALLBACK: Duration = Duration::from_secs(60);
const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

struct MaintenanceJob {
    name: &'static str,
    every: Duration,
    startup_stagger: Duration,
    scope: WorkerExecutionScope,
    run: Box<dyn Fn(PgPool) -> BoxFuture<'static, anyhow::Result<()>> + Send + Sync>,
}

fn job<F>(
    name: &'static str,
    every: Duration,
    startup_stagger_secs: u64,
    scope: WorkerExecutionScope,
    run: impl Fn(PgPool) -> F + Send + Sync + 'static,
) -> MaintenanceJob
where
    F: Future<Output = anyhow::Result<()>> + Send + 'static,
{
    MaintenanceJob {
        name,
        every,
        startup_stagger: Duration::from_secs(startup_stagger_secs),
        scope,
        run: Box::new(move |pool| Box::pin(run(pool))),
    }
}

fn job_table(retention: crate::config::PromptManifestRetentionConfig) -> Vec<MaintenanceJob> {
    vec![
        job(
            "maintenance.noop_heartbeat",
            15 * MINUTE,
            10,
            LeaderOnly,
            |_| async {
                tracing::info!(
                    job = "maintenance.noop_heartbeat",
                    "maintenance noop heartbeat fired"
                );
                Ok(())
            },
        ),
        job(
            "relay_signal_alerter",
            HOUR,
            30,
            LeaderOnly,
            |pool| async move {
                let crossed =
                    crate::services::observability::report_relay_signal_threshold_crossings_pg(
                        &pool,
                    )
                    .await?;
                tracing::info!(
                    job = "relay_signal_alerter",
                    signals_over_threshold = crossed,
                    "relay signal alerter completed"
                );
                Ok(())
            },
        ),
        job(
            "storage.cancel_tombstone_prune",
            30 * MINUTE,
            20,
            LeaderOnly,
            |pool| async move {
                let deleted = crate::db::cancel_tombstones::prune_expired_cancel_tombstones(&pool)
                    .await
                    .map_err(|error| anyhow::anyhow!("cancel_tombstone_prune failed: {error}"))?;
                if deleted > 0 {
                    tracing::info!(
                        job = "storage.cancel_tombstone_prune",
                        deleted,
                        "[maintenance] cancel_tombstone_prune removed expired rows"
                    );
                }
                Ok(())
            },
        ),
        job(
            "storage.prompt_manifest_retention",
            DAY,
            45,
            LeaderOnly,
            move |pool| prompt_manifest_retention(pool, retention.clone()),
        ),
        job("storage.target_sweep", 30 * DAY, 30, WorkerLocal, |_| {
            jobs::target_sweep::run(jobs::target_sweep::Config::default_runtime())
        }),
        job(
            "storage.worktree_orphan_sweep",
            HOUR,
            50,
            LeaderOnly,
            |pool| {
                jobs::worktree_orphan_sweep::run(
                    jobs::worktree_orphan_sweep::Config::default_runtime(),
                    Some(pool),
                )
            },
        ),
        job(
            "storage.tmp_pipeline_sweep",
            DAY,
            65,
            WorkerLocal,
            |pool| async move {
                jobs::tmp_pipeline_sweep::run(
                    jobs::tmp_pipeline_sweep::Config::default_runtime(),
                    Some(&pool),
                )
                .await
            },
        ),
        job(
            "storage.hang_dump_cleanup",
            7 * DAY,
            70,
            WorkerLocal,
            |_| jobs::hang_dump_cleanup::run(jobs::hang_dump_cleanup::Config::default_runtime()),
        ),
        job(
            "storage.db_retention",
            jobs::STORAGE_MAINTENANCE_INTERVAL,
            90,
            LeaderOnly,
            |pool| async move {
                let report = jobs::db_retention::db_retention_job(&pool, false).await?;
                tracing::info!(
                    job = "storage.db_retention",
                    tables = ?report.summary(),
                    "[maintenance] db_retention_job completed"
                );
                Ok(())
            },
        ),
        job(
            "memory.memento_consolidation",
            jobs::memento_consolidation::DEFAULT_INTERVAL,
            110,
            LeaderOnly,
            |_| jobs::memento_consolidation::run(),
        ),
        job(
            "discord.audit_recovery",
            Duration::from_secs(15),
            0,
            WorkerLocal,
            recover_discord_audit,
        ),
        job(
            "storage.frame_evidence_prune",
            HOUR,
            120,
            WorkerLocal,
            |_| async {
                use crate::services::tui_input::human_frame::history::v2::Registry;
                tokio::task::spawn_blocking(Registry::prune_idle)
                    .await?
                    .map_err(anyhow::Error::msg)
            },
        ),
        job("tui_o_nightly_replay", DAY, 0, WorkerLocal, |_| {
            nightly_replay::run(nightly_replay::configured_claude_projects_root())
        }),
        job(
            "rate_limit.codex_footer_quota",
            super::rate_limit_sync::backoff::RATE_LIMIT_SYNC_BASE_INTERVAL,
            0,
            WorkerLocal,
            |pool| async move {
                super::rate_limit_profiles::publish_shared_codex_quotas(&pool)
                    .await
                    .map_err(Into::into)
            },
        ),
        job(
            "campaign.land_node_prune",
            HOUR,
            0,
            LeaderOnly,
            |pool| async move {
                crate::db::campaigns::land_prune::sweep(&pool)
                    .await
                    .map_err(Into::into)
            },
        ),
    ]
}

async fn recover_discord_audit(pool: PgPool) -> anyhow::Result<()> {
    let published = crate::db::discord_audit::publish_pending(&pool, None).await;
    crate::services::imsg_reply::audit_receipts::flush_originless(&pool).await;
    published.map_err(Into::into)
}

async fn prompt_manifest_retention(
    pool: PgPool,
    config: crate::config::PromptManifestRetentionConfig,
) -> anyhow::Result<()> {
    if !config.enabled {
        tracing::debug!("skipping prompt_manifest_retention (disabled by config)");
        return Ok(());
    }
    let report = crate::db::prompt_manifests::apply_retention_policy(&pool, &config, false)
        .await
        .map_err(|error| anyhow::anyhow!("prompt_manifest_retention failed: {error}"))?;
    if report.trimmed_full_content > 0 {
        tracing::info!(
            trimmed = report.trimmed_full_content,
            horizon_at = ?report.horizon_at,
            "[maintenance] prompt_manifest_retention trimmed full content"
        );
    }
    Ok(())
}

fn jobs_in(
    table: &[MaintenanceJob],
    scope: WorkerExecutionScope,
) -> impl Iterator<Item = (usize, &MaintenanceJob)> {
    table
        .iter()
        .enumerate()
        .filter(move |(_, job)| job.scope == scope)
}

trait MaintenanceJobStore: Send + Sync {
    fn load(&self) -> BoxFuture<'_, Result<HashMap<String, String>, String>>;
    fn upsert<'a>(&'a self, key: &'a str, value: &'a str) -> BoxFuture<'a, Result<(), String>>;
}

impl MaintenanceJobStore for PgPool {
    fn load(&self) -> BoxFuture<'_, Result<HashMap<String, String>, String>> {
        Box::pin(async move {
            sqlx::query_as(
                "SELECT key, value FROM kv_meta
                 WHERE starts_with(key, 'maintenance_job:') AND value IS NOT NULL",
            )
            .fetch_all(self)
            .await
            .map(|rows| rows.into_iter().collect())
            .map_err(|error| error.to_string())
        })
    }

    fn upsert<'a>(&'a self, key: &'a str, value: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            sqlx::query(
                "INSERT INTO kv_meta (key, value)
                 VALUES ($1, $2)
                 ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
            )
            .bind(key)
            .bind(value)
            .execute(self)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
    }
}

struct Records(HashMap<String, String>);

impl Records {
    async fn load(store: &dyn MaintenanceJobStore) -> Self {
        Self(store.load().await.unwrap_or_else(|error| {
            tracing::warn!("[maintenance] failed to read job records: {error}");
            HashMap::new()
        }))
    }

    fn text(&self, record: &str, field: &str) -> Option<String> {
        self.0
            .get(&kv_key(record, field))
            .filter(|value| !value.trim().is_empty())
            .cloned()
    }

    fn number(&self, record: &str, field: &str) -> Option<i64> {
        self.0.get(&kv_key(record, field))?.parse().ok()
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
    let table = job_table(prompt_manifest_retention);
    tracing::info!(
        scope = scope.as_doc_str(),
        job_count = jobs_in(&table, scope).count(),
        "maintenance scheduler started"
    );
    let node = crate::services::platform::hostname_short();
    run_scheduler_loop(&pg_pool, &table, scope, &node, pg_pool.as_ref(), None).await;
}

pub(crate) async fn list_job_statuses_pg(pg_pool: PgPool) -> Vec<MaintenanceJobStatus> {
    let node = crate::services::platform::hostname_short();
    let records = Records::load(&pg_pool).await;
    let now = Utc::now();
    job_table(Default::default())
        .iter()
        .enumerate()
        .map(|(index, job)| job_status(job, index, &record_name(job, &node), &records, now))
        .collect()
}

async fn run_scheduler_loop(
    pg_pool: &PgPool,
    table: &[MaintenanceJob],
    scope: WorkerExecutionScope,
    node: &str,
    store: &dyn MaintenanceJobStore,
    max_completed_runs: Option<usize>,
) {
    let records = Records::load(store).await;
    let now = Utc::now();
    let mut next_runs = Vec::new();
    for (index, job) in jobs_in(table, scope) {
        let record = record_name(job, node);
        let last_run = records
            .number(&record, "last_run_ms")
            .and_then(datetime_from_millis);
        let next = startup_next_run(job, last_run, now, index);
        write_metric(store, &record, "next_run_ms", &millis(next)).await;
        next_runs.push((job, record, next));
    }

    let mut completed_runs = 0usize;
    loop {
        let now = Utc::now();
        for (job, record, next) in &mut next_runs {
            if now < *next {
                continue;
            }
            run_job_once(pg_pool, job, record, store).await;
            completed_runs = completed_runs.saturating_add(1);
            *next = add_duration(Utc::now(), job.every);
            write_metric(store, record, "next_run_ms", &millis(*next)).await;
            if max_completed_runs.is_some_and(|limit| completed_runs >= limit) {
                return;
            }
        }
        let due = next_runs.iter().map(|(_, _, next)| *next);
        tokio::time::sleep(next_scheduler_delay(Utc::now(), due)).await;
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

async fn run_job_once(
    pg_pool: &PgPool,
    job: &MaintenanceJob,
    record: &str,
    store: &dyn MaintenanceJobStore,
) {
    let start = Instant::now();
    tracing::info!(
        job = job.name,
        every_ms = duration_millis_i64(job.every),
        "maintenance job started"
    );
    write_metric(store, record, "last_status", "running").await;
    write_metric(store, record, "last_started_ms", &millis(Utc::now())).await;

    let result = (job.run)(pg_pool.clone()).await;
    let duration_ms = duration_millis_i64(start.elapsed());
    let records = Records::load(store).await;
    let bumped = |field| {
        let count = records.number(record, field).unwrap_or(0);
        count.saturating_add(1).to_string()
    };
    write_metric(store, record, "run_count", &bumped("run_count")).await;
    write_metric(store, record, "last_run_ms", &millis(Utc::now())).await;
    write_metric(store, record, "last_duration_ms", &duration_ms.to_string()).await;

    let (outcome, message) = match result {
        Ok(()) => ("ok", String::new()),
        Err(error) => ("error", error.to_string()),
    };
    write_metric(store, record, "last_status", outcome).await;
    write_metric(store, record, "last_error", &message).await;
    if outcome == "ok" {
        tracing::info!(
            job = job.name,
            duration_ms,
            outcome,
            "maintenance job completed"
        );
    } else {
        write_metric(store, record, "failure_count", &bumped("failure_count")).await;
        tracing::warn!(job = job.name, duration_ms, outcome, error = %message, "maintenance job completed");
    }
}

fn job_status(
    job: &MaintenanceJob,
    index: usize,
    record: &str,
    records: &Records,
    now: DateTime<Utc>,
) -> MaintenanceJobStatus {
    let last_run_ms = records.number(record, "last_run_ms");
    let next_run_ms = records.number(record, "next_run_ms").unwrap_or_else(|| {
        let last_run = last_run_ms.and_then(datetime_from_millis);
        startup_next_run(job, last_run, now, index).timestamp_millis()
    });
    let rfc3339 = |value| datetime_from_millis(value).map(|at| at.to_rfc3339());
    MaintenanceJobStatus {
        id: job.name.to_string(),
        name: job.name.to_string(),
        enabled: true,
        schedule: MaintenanceScheduleStatus {
            kind: "every",
            every_ms: duration_millis_i64(job.every),
            startup_stagger_ms: duration_millis_i64(job.startup_stagger),
        },
        state: MaintenanceJobState {
            status: "active",
            last_status: records
                .text(record, "last_status")
                .unwrap_or_else(|| "never".to_string()),
            last_run_at_ms: last_run_ms,
            last_run_at: last_run_ms.and_then(rfc3339),
            next_run_at_ms: Some(next_run_ms),
            next_run_at: rfc3339(next_run_ms),
            last_duration_ms: records.number(record, "last_duration_ms"),
            last_error: records.text(record, "last_error"),
            run_count: records.number(record, "run_count").unwrap_or(0),
            failure_count: records.number(record, "failure_count").unwrap_or(0),
        },
    }
}

async fn write_metric(store: &dyn MaintenanceJobStore, record: &str, field: &str, value: &str) {
    let key = kv_key(record, field);
    if let Err(error) = store.upsert(&key, value).await {
        tracing::warn!("[maintenance] failed to write {key}: {error}");
    }
}

fn startup_next_run(
    job: &MaintenanceJob,
    last_run: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    index: usize,
) -> DateTime<Utc> {
    last_run
        .map(|last| add_duration(last, job.every))
        .filter(|next| *next > now)
        .unwrap_or_else(|| {
            let index = u32::try_from(index).unwrap_or(u32::MAX);
            let stagger = EXTRA_STAGGER_PER_JOB.saturating_mul(index);
            add_duration(now, job.startup_stagger.saturating_add(stagger))
        })
}

fn add_duration(at: DateTime<Utc>, duration: Duration) -> DateTime<Utc> {
    at.checked_add_signed(chrono::Duration::milliseconds(duration_millis_i64(
        duration,
    )))
    .unwrap_or(at)
}

fn duration_millis_i64(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

fn millis(value: DateTime<Utc>) -> String {
    value.timestamp_millis().to_string()
}

fn datetime_from_millis(value: i64) -> Option<DateTime<Utc>> {
    Utc.timestamp_millis_opt(value).single()
}

fn kv_key(record: &str, field: &str) -> String {
    format!("maintenance_job:{record}:{field}")
}

fn record_name(job: &MaintenanceJob, node: &str) -> String {
    match job.scope {
        LeaderOnly => job.name.to_string(),
        WorkerLocal => format!("{}:{node}", job.name),
    }
}

#[cfg(test)]
mod registry_membership_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, PoisonError};

    #[test]
    fn static_registry_includes_disk_gc_jobs() {
        let table = job_table(Default::default());
        let names: Vec<&'static str> = table.iter().map(|job| job.name).collect();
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
                "{expected} must be scheduled. present jobs: {names:?}"
            );
        }
    }

    /// #3561 — the relay-loss operator monitor must be registered so the
    /// leader scheduler actually evaluates the relay signal thresholds hourly;
    /// otherwise the signal report silently never runs.
    #[test]
    fn static_registry_includes_relay_signal_alerter() {
        let table = job_table(Default::default());
        let names: Vec<&'static str> = table.iter().map(|job| job.name).collect();
        assert!(
            names.contains(&"relay_signal_alerter"),
            "relay_signal_alerter must be registered so the leader scheduler \
             evaluates relay-loss signal thresholds hourly (#3561). \
             present jobs: {names:?}"
        );
    }

    #[test]
    fn land_pruning_runs_hourly_on_the_leader() {
        let table = job_table(Default::default());
        let (_, job) = jobs_in(&table, LeaderOnly)
            .find(|(_, job)| job.name == "campaign.land_node_prune")
            .unwrap();
        assert_eq!(job.every, HOUR);
    }

    #[tokio::test]
    async fn tui_o_nightly_replay_logs_daily_summary_and_blocked_line() {
        let table = job_table(Default::default());
        let (_, registered) = jobs_in(&table, WorkerLocal)
            .find(|(_, job)| job.name == "tui_o_nightly_replay")
            .unwrap();
        assert_eq!(registered.every, DAY);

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
        let projects = root.path().to_path_buf();
        let job = job("replay", DAY, 0, WorkerLocal, move |_| {
            nightly_replay::run(Some(projects.clone()))
        });
        let pool = PgPool::connect_lazy("postgres://fixture@127.0.0.1:1/unused").unwrap();
        run_job_once(&pool, &job, "replay", &MemoryStore::default()).await;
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

    fn probe(scope: WorkerExecutionScope) -> (MaintenanceJob, Arc<AtomicUsize>) {
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = runs.clone();
        let probe = job("probe", DAY, 0, scope, move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }
        });
        (probe, runs)
    }

    #[derive(Default)]
    struct MemoryStore(Mutex<HashMap<String, String>>);

    impl MaintenanceJobStore for MemoryStore {
        fn load(&self) -> BoxFuture<'_, Result<HashMap<String, String>, String>> {
            let rows = self
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            Box::pin(async { Ok(rows) })
        }

        fn upsert<'a>(&'a self, key: &'a str, value: &'a str) -> BoxFuture<'a, Result<(), String>> {
            let mut rows = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            rows.insert(key.into(), value.into());
            Box::pin(async { Ok(()) })
        }
    }

    async fn boot(
        (job, runs): &(MaintenanceJob, Arc<AtomicUsize>),
        scope: WorkerExecutionScope,
        node: &str,
        store: &MemoryStore,
    ) -> usize {
        let pool = PgPool::connect_lazy("postgres://fixture@127.0.0.1:1/unused").unwrap();
        let table = std::slice::from_ref(job);
        let run = run_scheduler_loop(&pool, table, scope, node, store, Some(1));
        let _ = tokio::time::timeout(Duration::from_secs(60), run).await;
        runs.load(Ordering::SeqCst)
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
            let job = probe(job_scope);
            let ran = boot(&job, loop_scope, "node-a", &MemoryStore::default()).await;
            assert_eq!(ran, runs, "{job_scope:?} job on the {loop_scope:?} loop");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn one_nodes_run_record_does_not_defer_another_nodes_run() {
        let job = probe(WorkerLocal);
        let store = MemoryStore::default();
        for (node, runs) in [("node-a", 1), ("node-b", 2), ("node-a", 2)] {
            assert_eq!(boot(&job, WorkerLocal, node, &store).await, runs, "{node}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_shared_run_record_defers_only_leader_jobs() {
        for (scope, runs) in [(WorkerLocal, 1), (LeaderOnly, 0)] {
            let store = MemoryStore::default();
            let last_run = millis(Utc::now());
            let key = "maintenance_job:probe:last_run_ms";
            store.upsert(key, &last_run).await.unwrap();
            let job = probe(scope);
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
            let _ = recover_discord_audit(pool.clone()).await;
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
        let table = job_table(Default::default());
        assert_eq!(
            jobs_in(&table, WorkerLocal)
                .map(|(_, job)| job.name)
                .collect::<Vec<_>>(),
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
