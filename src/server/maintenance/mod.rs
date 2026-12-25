use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeZone, Utc};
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
    startup_stagger: Option<Duration>,
    scope: WorkerExecutionScope,
    persist_runs: bool,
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
        startup_stagger: Some(Duration::from_secs(startup_stagger_secs)),
        scope,
        persist_runs: true,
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
            "storage.prompt_manifest_retention",
            DAY,
            45,
            LeaderOnly,
            move |pool| prompt_manifest_retention(pool, retention.clone()),
        ),
        job("storage.target_sweep", 30 * DAY, 30, WorkerLocal, |_| {
            jobs::target_sweep::run()
        }),
        job(
            "storage.worktree_orphan_sweep",
            HOUR,
            50,
            LeaderOnly,
            jobs::worktree_orphan_sweep::run,
        ),
        job(
            "storage.tmp_pipeline_sweep",
            DAY,
            65,
            WorkerLocal,
            |pool| async move { jobs::tmp_pipeline_sweep::run(Some(&pool)).await },
        ),
        job(
            "storage.hang_dump_cleanup",
            7 * DAY,
            70,
            WorkerLocal,
            |_| jobs::hang_dump_cleanup::run(),
        ),
        job(
            "storage.db_retention",
            jobs::STORAGE_MAINTENANCE_INTERVAL,
            90,
            LeaderOnly,
            |pool| async move {
                let report = jobs::db_retention::db_retention_job(&pool).await?;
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
        MaintenanceJob {
            persist_runs: false,
            ..job(
                "discord.audit_recovery",
                Duration::from_secs(15),
                0,
                WorkerLocal,
                recover_discord_audit,
            )
        },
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
        MaintenanceJob {
            persist_runs: false,
            startup_stagger: None,
            ..job(
                "rate_limit.codex_footer_quota",
                super::rate_limit_sync::backoff::RATE_LIMIT_SYNC_BASE_INTERVAL,
                0,
                WorkerLocal,
                |pool| async move {
                    crate::services::turn_summary_line::quota::publish_shared_profile_quotas(&pool)
                        .await
                        .map_err(Into::into)
                },
            )
        },
        job(
            "storage.project_files",
            DAY,
            80,
            WorkerLocal,
            crate::services::project_engine::retention::sweep,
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
    if report.trimmed_full_content > 0 || report.deleted_manifests > 0 {
        tracing::info!(
            trimmed = report.trimmed_full_content,
            deleted_manifests = report.deleted_manifests,
            horizon_at = ?report.horizon_at,
            "[maintenance] prompt_manifest_retention applied"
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

type MetricBatch = BTreeMap<String, String>;

trait MaintenanceJobStore: Send + Sync {
    fn load(&self) -> BoxFuture<'_, Result<HashMap<String, String>, String>>;
    fn upsert<'a>(&'a self, metrics: &'a MetricBatch) -> BoxFuture<'a, Result<(), String>>;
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

    fn upsert<'a>(&'a self, metrics: &'a MetricBatch) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let (keys, values): (Vec<_>, Vec<_>) = metrics
                .iter()
                .filter_map(|(key, value)| {
                    if key.contains('\0') || value.contains('\0') {
                        warn_write_failure([key], "PostgreSQL text cannot contain NUL");
                        None
                    } else {
                        Some((key.as_str(), value.as_str()))
                    }
                })
                .unzip();
            if keys.is_empty() {
                return Ok(());
            }
            sqlx::query(
                "INSERT INTO kv_meta (key, value)
                 SELECT * FROM UNNEST($1::text[], $2::text[])
                 ON CONFLICT (key) DO UPDATE SET value = CASE
                     WHEN EXCLUDED.key ~ ':(run|failure)_count$' THEN
                         CASE WHEN substring(kv_meta.value FROM '^[+-]?[0-9]{1,19}$')::numeric
                                   BETWEEN -9223372036854775808 AND 9223372036854775807
                              THEN LEAST(kv_meta.value::numeric + 1, 9223372036854775807)::text
                              ELSE '1' END
                     ELSE EXCLUDED.value END",
            )
            .bind(keys)
            .bind(values)
            .execute(self)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
    }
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

async fn run_scheduler_loop(
    pg_pool: &PgPool,
    table: &[MaintenanceJob],
    scope: WorkerExecutionScope,
    node: &str,
    store: &dyn MaintenanceJobStore,
    max_completed_runs: Option<usize>,
) {
    let records = store.load().await.unwrap_or_else(|error| {
        tracing::warn!("[maintenance] failed to read job records: {error}");
        HashMap::new()
    });
    let now = Utc::now();
    let mut next_runs = Vec::new();
    let mut initial = MetricBatch::new();
    for (index, job) in jobs_in(table, scope) {
        let record = job.persist_runs.then(|| record_name(job, node));
        let last_run = record
            .as_ref()
            .and_then(|key| records.get(&kv_key(key, "last_run_ms")))
            .and_then(|value| value.parse().ok())
            .and_then(datetime_from_millis);
        let next = startup_next_run(job, last_run, now, index);
        if let Some(key) = &record {
            initial.insert(kv_key(key, "next_run_ms"), millis(next));
        }
        next_runs.push((job, record, next));
    }
    write_metrics(store, initial).await;

    let mut completed_runs = 0usize;
    loop {
        let now = Utc::now();
        for (job, record, next) in &mut next_runs {
            if now < *next {
                continue;
            }
            *next = run_job_once(pg_pool, job, record.as_deref(), store).await;
            completed_runs = completed_runs.saturating_add(1);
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
    record: Option<&str>,
    store: &dyn MaintenanceJobStore,
) -> DateTime<Utc> {
    let start = Instant::now();
    let every_ms = duration_millis_i64(job.every);
    tracing::info!(job = job.name, every_ms, "maintenance job started");
    if let Some(key) = record {
        let started = MetricBatch::from([
            (kv_key(key, "last_status"), "running".into()),
            (kv_key(key, "last_started_ms"), millis(Utc::now())),
        ]);
        write_metrics(store, started).await;
    }

    let timeout = 10 * MINUTE;
    let result = tokio::time::timeout(timeout, (job.run)(pg_pool.clone()))
        .await
        .unwrap_or_else(|_| anyhow::bail!("maintenance job timed out after {timeout:?}"));
    let duration_ms = duration_millis_i64(start.elapsed());
    let finished = Utc::now();
    let next = add_duration(finished, job.every);
    let job = job.name;
    let (outcome, message) = match result {
        Ok(()) => {
            tracing::info!(
                job,
                duration_ms,
                outcome = "ok",
                "maintenance job completed"
            );
            ("ok", String::new())
        }
        Err(error) => {
            tracing::warn!(job, duration_ms, outcome = "error", %error, "maintenance job completed");
            ("error", error.to_string())
        }
    };
    let Some(record) = record else {
        return next;
    };
    let mut completed = MetricBatch::from([
        (kv_key(record, "run_count"), "1".into()),
        (kv_key(record, "last_run_ms"), millis(finished)),
        (kv_key(record, "next_run_ms"), millis(next)),
        (kv_key(record, "last_duration_ms"), duration_ms.to_string()),
        (kv_key(record, "last_status"), outcome.into()),
        (kv_key(record, "last_error"), message),
    ]);
    if outcome == "error" {
        completed.insert(kv_key(record, "failure_count"), "1".into());
    }
    write_metrics(store, completed).await;
    next
}

async fn write_metrics(store: &dyn MaintenanceJobStore, metrics: MetricBatch) {
    if !metrics.is_empty()
        && let Err(error) = store.upsert(&metrics).await
    {
        warn_write_failure(metrics.keys(), &error);
    }
}

fn warn_write_failure(keys: impl std::fmt::Debug, error: &str) {
    tracing::warn!(?keys, "[maintenance] failed to write job records: {error}");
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
            let delay = job
                .startup_stagger
                .map_or(job.every, |start| start.saturating_add(stagger));
            add_duration(now, delay)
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
        run_job_once(&pool, &job, Some("replay"), &MemoryStore::default()).await;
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

        fn upsert<'a>(&'a self, metrics: &'a MetricBatch) -> BoxFuture<'a, Result<(), String>> {
            let mut rows = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            rows.extend(metrics.clone());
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

    #[tokio::test]
    async fn idle_audit_recovery_leaves_kv_meta_untouched_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::raw_sql(
            "CREATE TABLE observed_writes (operation TEXT);
             CREATE FUNCTION observe_write() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 INSERT INTO observed_writes VALUES (TG_OP);
                 RETURN NULL;
             END; $$;
             CREATE TRIGGER observe_write AFTER INSERT OR UPDATE OR DELETE ON kv_meta
             FOR EACH STATEMENT EXECUTE FUNCTION observe_write();",
        )
        .execute(&pool)
        .await
        .unwrap();

        let table = job_table(Default::default());
        let (_, audit) = jobs_in(&table, WorkerLocal)
            .find(|(_, job)| job.name == "discord.audit_recovery")
            .unwrap();
        run_scheduler_loop(
            &pool,
            std::slice::from_ref(audit),
            WorkerLocal,
            "node-a",
            &pool,
            Some(2),
        )
        .await;
        let writes: Vec<String> = sqlx::query_scalar("SELECT operation FROM observed_writes")
            .fetch_all(&pool)
            .await
            .unwrap();
        pool.close().await;
        db.drop().await;
        assert!(writes.is_empty(), "idle audit wrote kv_meta: {writes:?}");
    }

    #[tokio::test]
    async fn worker_refreshes_quota_without_persisting_run_records_pg() {
        use crate::services::turn_summary_line::quota::codex_exhausted_reset;

        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (index, mut quota) = job_table(Default::default())
            .into_iter()
            .enumerate()
            .find(|(_, job)| job.scope == WorkerLocal && job.name == "rate_limit.codex_footer_quota")
            .unwrap();
        let now = Utc::now();
        let reset = now.timestamp() + 3_600;
        let profile = "worker-quota-no-run-record";
        let data = serde_json::json!({"buckets": [
            {"name": "5h", "used": 100, "limit": 100, "reset": reset}
        ]});
        sqlx::query(
            "INSERT INTO rate_limit_cache (provider, profile_id, data, fetched_at)
             VALUES ('codex', $1, $2, $3)",
        )
        .bind(profile)
        .bind(data.to_string())
        .bind(now.timestamp())
        .execute(&pool)
        .await
        .unwrap();

        let first = startup_next_run(&quota, None, now, index);
        let interval = quota.every;
        quota.every = Duration::ZERO;
        run_scheduler_loop(
            &pool,
            std::slice::from_ref(&quota),
            WorkerLocal,
            "quota-fixture",
            &pool,
            Some(1),
        )
        .await;
        let stored: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM kv_meta WHERE starts_with(key, 'maintenance_job:rate_limit.codex_footer_quota:')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let published = codex_exhausted_reset(profile, now, |id| id == profile);
        pool.close().await;
        db.drop().await;
        assert_eq!(published.map(|at| at.timestamp()), Some(reset));
        assert_eq!(stored, 0);
        assert_eq!(interval, Duration::from_secs(120));
        assert!(first <= add_duration(now, interval));
    }

    #[tokio::test]
    async fn maintenance_writes_one_statement_per_record_phase_pg() {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::raw_sql(
            "CREATE TABLE maintenance_writes (id BIGSERIAL PRIMARY KEY, fields JSONB NOT NULL);
             CREATE FUNCTION capture_maintenance_write() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 INSERT INTO maintenance_writes(fields)
                 SELECT jsonb_object_agg(key, value) FROM kv_meta WHERE starts_with(key, 'maintenance_job:');
                 RETURN NULL;
             END; $$;
             CREATE TRIGGER capture_maintenance_write AFTER INSERT ON kv_meta
             FOR EACH STATEMENT EXECUTE FUNCTION capture_maintenance_write();",
        )
        .execute(&pool)
        .await
        .unwrap();

        let success = job("probe", DAY, 0, WorkerLocal, |pool| async move {
            let running: String = sqlx::query_scalar("SELECT value FROM kv_meta WHERE key = $1")
                .bind(kv_key("probe:node-a", "last_status"))
                .fetch_one(&pool)
                .await?;
            assert_eq!(running, "running");
            Ok(())
        });
        let deferred = || {
            job("deferred", DAY, 60, WorkerLocal, |_| async {
                panic!("not due")
            })
        };
        let table = [success, deferred(), deferred()];
        let record = record_name(&table[0], "node-a");
        run_scheduler_loop(&pool, &table, WorkerLocal, "node-a", &pool, Some(1)).await;
        let failure = job("probe", DAY, 0, WorkerLocal, |_| async {
            anyhow::bail!("probe failure")
        });
        run_job_once(&pool, &failure, Some(&record), &pool).await;
        let bad_error = job("probe", DAY, 0, WorkerLocal, |_| async {
            anyhow::bail!("probe\0failure")
        });
        run_job_once(&pool, &bad_error, Some(&record), &pool).await;
        run_job_once(&pool, &table[0], Some(&record), &pool).await;

        let states: Vec<serde_json::Value> =
            sqlx::query_scalar("SELECT fields FROM maintenance_writes ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        let field = |i: usize, name: &str| states[i][kv_key(&record, name)].as_str();
        let number = |i, name| field(i, name).unwrap().parse::<i64>().unwrap();
        assert!(states[0][kv_key("deferred:node-a", "next_run_ms")].is_string());
        assert!(number(0, "next_run_ms") > 0);
        assert_eq!(field(0, "last_started_ms"), None);
        assert_eq!(field(1, "last_status"), Some("running"));
        assert!(number(1, "last_started_ms") > 0);
        assert_eq!(field(1, "run_count"), None);
        assert_eq!(field(2, "last_status"), Some("ok"));
        assert_eq!(field(2, "last_error"), Some(""));
        assert_eq!(number(2, "run_count"), 1);
        assert!(number(2, "last_run_ms") > 0);
        assert!(number(2, "last_duration_ms") >= 0);
        assert_eq!(field(2, "failure_count"), None);
        assert_eq!(
            number(2, "next_run_ms"),
            number(2, "last_run_ms") + duration_millis_i64(DAY)
        );
        assert!(number(2, "next_run_ms") > number(0, "next_run_ms"));
        for (index, runs, failures, status, error) in [
            (4, 2, 1, "error", "probe failure"),
            (6, 3, 2, "error", "probe failure"),
            (8, 4, 2, "ok", ""),
        ] {
            assert_eq!(field(index - 1, "last_status"), Some("running"));
            assert_eq!(field(index, "last_status"), Some(status));
            assert_eq!(field(index, "last_error"), Some(error));
            assert_eq!(number(index, "run_count"), runs);
            assert_eq!(number(index, "failure_count"), failures);
            assert_eq!(
                number(index, "next_run_ms"),
                number(index, "last_run_ms") + duration_millis_i64(DAY)
            );
        }
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn run_job_once_cancels_overdue_job_and_records_failure() {
        let pool = PgPool::connect_lazy("postgres://fixture@127.0.0.1:1/unused").unwrap();
        let store = MemoryStore::default();
        let job = job("slow", DAY, 0, WorkerLocal, |_| async {
            tokio::time::sleep(HOUR).await;
            Ok(())
        });
        let start = tokio::time::Instant::now();
        run_job_once(&pool, &job, Some(job.name), &store).await;
        assert!(start.elapsed() < HOUR);
        let rows = store.load().await.unwrap();
        assert_eq!(rows[&kv_key(job.name, "last_status")], "error");
        assert!(rows[&kv_key(job.name, "last_error")].contains("timed out"));
        assert_eq!(rows[&kv_key(job.name, "failure_count")], "1");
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
            store
                .upsert(&[(key.to_owned(), last_run)].into())
                .await
                .unwrap();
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
                "storage.project_files",
            ]
        );
    }
}
