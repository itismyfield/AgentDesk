use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeZone, Utc};
use sqlx::PgPool;

mod database;
mod nightly_replay;

use super::worker_registry::WorkerExecutionScope::{self, LeaderOnly, WorkerLocal};
use crate::server::routes::health_api;
use crate::services::chat::status::HealthRegistry;
use crate::services::cluster::node_registry::ClusterRuntime;
use crate::services::maintenance::jobs;
use crate::services::routines::discord_port::RoutineBotHttpPort;
use adk_runtime::services::observability::ops_alerts;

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

pub(crate) async fn check_ops_alerts(
    pool: &PgPool,
    runtime: Option<(&HealthRegistry, &dyn RoutineBotHttpPort)>,
    cluster: &ClusterRuntime,
    clock: impl FnOnce() -> DateTime<Utc>,
) -> anyhow::Result<()> {
    use crate::domain::agent_handoff::InterruptPolicy;
    use crate::services::chat::status::routine_ports::{RoutineTarget, scheduled_routine_target};
    use crate::services::project_engine::agent::parent_of;
    use crate::services::routines::discord_port::{RoutineInputClaim, RoutineTurnStartRequest};

    let Some(activation) = crate::config_live_reload::ops_alerts_since() else {
        return Ok(());
    };
    ops_alerts::untracked(async {
        let started = tokio::time::Instant::now();
        let config =
            crate::config::snapshot().ok_or_else(|| anyhow::anyhow!("missing live settings"))?;
        let (name, workspace) = crate::config::workspaces::ops(&config.workspaces)
            .ok_or_else(|| anyhow::anyhow!("ops alerts disabled"))?;
        let agent = &workspace.decision_agent;
        let scope = crate::domain::pipeline::digest(&(name, agent));
        let route = parent_of(pool, agent, None).await;
        let recipient = route.as_ref().map_or(0, |(_, id)| *id);
        let sample = match runtime {
            Some((registry, _)) => Some(
                health_api::ops_sample(pool, registry, &config, recipient, started.elapsed())
                    .await?,
            ),
            None => None,
        };
        let mut responsible = runtime.is_some() || cluster.leader_epoch().is_some();
        let target = async {
            let (registry, bots) = runtime?;
            let (provider, parent) = route.as_ref().ok()?;
            if config.cluster.enabled {
                let RoutineTarget::Node(node) = scheduled_routine_target(
                    pool,
                    Some(registry),
                    Some(agent),
                    Some("channel"),
                    &Default::default(),
                    (cluster.instance_id(), cluster.is_clustered()),
                )
                .await
                .ok()?
                else {
                    return None;
                };
                responsible = node == cluster.instance_id();
                if !responsible {
                    return None;
                }
            }
            if sample.as_ref()?.recipient_busy {
                return None;
            }
            let target = bots.input_target(provider, *parent, false).await.ok()?;
            Some((bots, target))
        }
        .await;
        let (input, unknown, pending) = ops_alerts::check(
            pool,
            cluster.instance_id(),
            || cluster.leader_epoch(),
            (&config, &scope, recipient, target.is_some()),
            activation,
            sample,
            clock(),
        )
        .await?;
        if !unknown.is_empty()
            && let Some((registry, _)) = runtime
        {
            let _ = tokio::time::timeout(
                Duration::from_secs(5),
                registry.resolve_ops_channels(unknown),
            )
            .await;
        }
        anyhow::ensure!(
            !pending || !responsible || target.is_some(),
            "workspace ops alerts pending: recipient unavailable"
        );
        let (Some(input), Some((bots, target))) = (input, target) else {
            return Ok(());
        };
        let (provider, parent) = route?;
        let owner = (
            pool.clone(),
            agent.clone(),
            provider.clone(),
            config.clone(),
        );
        let admission = RoutineInputClaim::new(move || {
            let (db, agent, expected, settings) = owner.clone();
            Box::pin(async move {
                Ok(crate::db::global_stop::current(&db).await?.is_none()
                    && parent_of(&db, &agent, None).await? == (expected, parent)
                    && crate::config::snapshot().is_some_and(|live| Arc::ptr_eq(&live, &settings))
                    && crate::config_live_reload::ops_alerts_since() == Some(activation))
            })
        });
        bots.start_agent_turn(
            &target,
            RoutineTurnStartRequest {
                admission,
                interrupt_policy: Some(InterruptPolicy::NextTurn),
                provider,
                parent_channel_id: parent,
                channel_id: parent,
                prompt: input.prompt(),
                origin_id: input.origin_id.clone(),
            },
        )
        .await?;
        input.accepted(pool, &scope).await
    })
    .await
}

fn job_table(
    retention: crate::config::PromptManifestRetentionConfig,
    registry: Option<Arc<HealthRegistry>>,
    cluster: ClusterRuntime,
) -> Vec<MaintenanceJob> {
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
            WorkerLocal,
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
        MaintenanceJob {
            persist_runs: false,
            startup_stagger: None,
            ..job(
                "workspace_ops_alerts",
                MINUTE,
                0,
                WorkerLocal,
                move |pool| {
                    let registry = registry.clone();
                    let cluster = cluster.clone();
                    async move {
                        let runtime = registry
                            .as_deref()
                            .map(|r| (r, r as &dyn RoutineBotHttpPort));
                        check_ops_alerts(&pool, runtime, &cluster, Utc::now).await
                    }
                },
            )
        },
    ]
}

async fn recover_discord_audit(pool: PgPool) -> anyhow::Result<()> {
    let published =
        crate::db::discord_audit::publish_pending(crate::config::runtime_root, &pool, None).await;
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
    let report = crate::db::prompt_manifests::apply_retention_policy(
        &pool,
        config.enabled,
        config.full_content_days,
        false,
    )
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
                "SELECT scope_key, value FROM kv_meta
                 WHERE setting_name='maintenance_job' AND value IS NOT NULL",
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
            crate::db::postgres::shared_config::record_maintenance_kv_meta(self, keys, values)
                .await
                .map_err(|error| error.to_string())
        })
    }
}

pub(crate) async fn scheduler_loop(
    pg_pool: Arc<PgPool>,
    prompt_manifest_retention: crate::config::PromptManifestRetentionConfig,
    scope: WorkerExecutionScope,
    registry: Option<Arc<HealthRegistry>>,
    cluster: ClusterRuntime,
) {
    let table = job_table(prompt_manifest_retention, registry.clone(), cluster.clone());
    tracing::info!(
        scope = scope.as_doc_str(),
        job_count = jobs_in(&table, scope).count(),
        "maintenance scheduler started"
    );
    let node = crate::services::platform::hostname_short();
    let scheduler = run_scheduler_loop(&pg_pool, &table, scope, &node, pg_pool.as_ref(), None);
    if scope == WorkerLocal
        && let Some(registry) = registry
    {
        tokio::select! {
            () = scheduler => {},
            () = database::run(&pg_pool, &registry, &cluster) => {},
        }
    } else {
        scheduler.await;
    }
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
    format!("{record}:{field}")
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
            let key = kv_key("probe", "last_run_ms");
            store.upsert(&[(key, last_run)].into()).await.unwrap();
            let job = probe(scope);
            assert_eq!(boot(&job, scope, "node-a", &store).await, runs, "{scope:?}");
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn originless_turn_audit_flushes_without_next_request_pg() {
        use crate::db::imsg_reply::DeliveryAuditEntry;
        use crate::services::chat::runtime_store::runtime_root;
        use crate::services::imsg_reply::audit_receipts::record_originless;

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

    #[cfg(unix)]
    mod database_alerts {
        use super::*;

        const DOWN: &str = "1분 넘게 연결하지 못했어요";
        const BACK: &str = "다시 연결됐어요";

        #[derive(Clone, Copy, Debug)]
        enum Link {
            Up,
            Refused,
            Silent,
        }

        async fn database_link(
            listener: tokio::net::TcpListener,
            upstream: (String, u16),
            link: tokio::sync::watch::Receiver<Link>,
        ) {
            let mut open = tokio::task::JoinSet::new();
            loop {
                let (mut client, _) = listener.accept().await.unwrap();
                let (upstream, mut link) = (upstream.clone(), link.clone());
                open.spawn(async move {
                    let mut server = tokio::net::TcpStream::connect(upstream).await.unwrap();
                    let cut = tokio::select! {
                        biased;
                        cut = link.wait_for(|link| !matches!(link, Link::Up)) => *cut.unwrap(),
                        _ = tokio::io::copy_bidirectional(&mut client, &mut server) => return,
                    };
                    if matches!(cut, Link::Silent) {
                        std::future::pending::<()>().await;
                    }
                });
            }
        }

        struct AlertWorld {
            pool: PgPool,
            linked: PgPool,
            link: tokio::sync::watch::Sender<Link>,
            link_task: tokio::task::JoinHandle<()>,
            posts: Arc<Mutex<Vec<String>>>,
            unanswered: Arc<std::sync::atomic::AtomicBool>,
            registry: HealthRegistry,
            _rest: Box<dyn std::any::Any>,
            db: crate::db::test_postgres_db::TestPostgresDb,
            _live: crate::config_live_reload::TestLiveGuard,
            _root: crate::config::TestRuntimeRootGuard,
        }

        fn route_alerts(enabled: bool) {
            let mut config = crate::config::Config::default();
            let space = serde_json::json!({"name": "lab", "tools_dir": "", "ops_alerts": enabled, "decision_agent": "ops-agent"});
            config
                .workspaces
                .insert("lab".into(), serde_json::from_value(space).unwrap());
            crate::config_live_reload::install(config);
        }

        impl AlertWorld {
            async fn open() -> Self {
                use crate::services::chat::status::register_inject_runtime;
                use crate::services::chat::test_fixtures::discord_http::MockDiscord;
                let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
                let live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
                route_alerts(true);
                let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
                let pool = db.connect_and_migrate().await;
                sqlx::query(
                    "INSERT INTO agents (id, name, provider, discord_channel_cc)
                 VALUES ('ops-agent', 'ops agent', 'claude', '13343')",
                )
                .execute(&pool)
                .await
                .unwrap();
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let options = (*pool.connect_options()).clone();
                let upstream = (options.get_host().to_owned(), options.get_port());
                let linked = sqlx::postgres::PgPoolOptions::new().connect_lazy_with(
                    options
                        .host("127.0.0.1")
                        .port(listener.local_addr().unwrap().port()),
                );
                let (link, state) = tokio::sync::watch::channel(Link::Up);
                let link_task = tokio::spawn(database_link(listener, upstream, state));
                let posts: Arc<Mutex<Vec<String>>> = Arc::default();
                let unanswered: Arc<std::sync::atomic::AtomicBool> = Arc::default();
                let (seen, hold) = (posts.clone(), unanswered.clone());
                let discord = MockDiscord::start_with_request(move |_, uri, body| {
                    assert!(uri.path().ends_with("/channels/13343/messages"));
                    seen.lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(body).into_owned());
                    let hold = hold.load(Ordering::SeqCst);
                    async move {
                        if hold {
                            std::future::pending::<()>().await;
                        }
                        None
                    }
                })
                .await;
                let rest = crate::services::chat::state::test_rest::install(discord.http.clone());
                let registry = crate::services::chat::outbound::registry::new_registry();
                register_inject_runtime(&registry, &[13343], None).await;
                Self {
                    pool,
                    linked,
                    link,
                    link_task,
                    posts,
                    unanswered,
                    registry,
                    _rest: Box::new((rest, discord)),
                    db,
                    _live: live,
                    _root: root,
                }
            }

            async fn server(&self, registry: &HealthRegistry, leader: bool, script: impl Future) {
                let node = ClusterRuntime::test_node("local", leader);
                tokio::select! {
                    () = database::run(&self.linked, registry, &node) => unreachable!(),
                    _ = script => {}
                }
            }

            async fn pass(&self, seconds: u64) {
                for _ in 0..seconds / 10 {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    tokio::time::pause();
                    tokio::time::advance(Duration::from_secs(10)).await;
                    tokio::time::resume();
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }

            async fn outage(&self, link: Link, seconds: u64) {
                self.pass(20).await;
                self.link.send_replace(link);
                self.pass(seconds).await;
            }

            async fn recover(&self) {
                self.link.send_replace(Link::Up);
                self.pass(50).await;
            }

            fn notices(&self) -> Vec<&'static str> {
                let posts = std::mem::take(&mut *self.posts.lock().unwrap());
                posts
                    .iter()
                    .map(|post| {
                        let known = [DOWN, BACK].into_iter().find(|text| post.contains(text));
                        known.unwrap_or_else(|| panic!("unexpected notice: {post}"))
                    })
                    .collect()
            }

            async fn close(self) {
                self.linked.close().await;
                self.link_task.abort();
                let _ = self.link_task.await;
                self.pool.close().await;
                self.db.drop().await;
            }
        }

        fn in_alert_world(check: impl AsyncFnOnce(&AlertWorld)) {
            crate::config::snapshot_reader_support::isolated(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                runtime.block_on(async {
                    let world = AlertWorld::open().await;
                    check(&world).await;
                    world.close().await;
                });
            });
        }

        #[test]
        fn database_recovery_is_announced_once_after_every_possible_down_notice_pg() {
            in_alert_world(async |world| {
                let mut seen = Vec::new();
                for (link, unanswered) in [
                    (Link::Refused, false),
                    (Link::Refused, true),
                    (Link::Silent, false),
                ] {
                    world
                        .server(&world.registry, true, async {
                            world.unanswered.store(unanswered, Ordering::SeqCst);
                            world.outage(link, 120).await;
                            world.unanswered.store(false, Ordering::SeqCst);
                            world.recover().await;
                        })
                        .await;
                    seen.push(world.notices());
                }
                assert_eq!(seen, vec![vec![DOWN, BACK]; 3]);
            });
        }

        #[test]
        fn database_recovery_is_announced_once_by_the_restarted_server_pg() {
            in_alert_world(async |world| {
                world
                    .server(&world.registry, true, world.outage(Link::Refused, 120))
                    .await;
                assert_eq!(world.notices(), [DOWN]);
                let booting = crate::services::chat::outbound::registry::new_registry();
                world.server(&booting, false, world.recover()).await;
                assert_eq!(world.notices(), [""; 0]);
                world.server(&world.registry, false, world.recover()).await;
                assert_eq!(world.notices(), [BACK]);
                world.server(&world.registry, true, world.recover()).await;
                assert_eq!(world.notices(), [""; 0]);
            });
        }

        #[test]
        fn unannounced_or_disabled_database_outages_never_announce_a_recovery_pg() {
            in_alert_world(async |world| {
                for (leader, seconds) in [(true, 40), (false, 120)] {
                    world
                        .server(&world.registry, leader, async {
                            world.outage(Link::Refused, seconds).await;
                            world.recover().await;
                        })
                        .await;
                    world.server(&world.registry, true, world.recover()).await;
                    assert_eq!(world.notices(), [""; 0]);
                }
                world
                    .server(&world.registry, true, async {
                        world.outage(Link::Refused, 120).await;
                        route_alerts(false);
                        world.pass(20).await;
                        route_alerts(true);
                        world.recover().await;
                    })
                    .await;
                world.server(&world.registry, true, world.recover()).await;
                assert_eq!(world.notices(), [DOWN]);
            });
        }
    }

    #[test]
    fn only_node_local_jobs_run_outside_the_leader() {
        let table = job_table(
            Default::default(),
            None,
            ClusterRuntime::test_node("local", false),
        );
        assert_eq!(
            jobs_in(&table, WorkerLocal)
                .map(|(_, job)| job.name)
                .collect::<Vec<_>>(),
            [
                "storage.target_sweep",
                "storage.worktree_orphan_sweep",
                "storage.tmp_pipeline_sweep",
                "storage.hang_dump_cleanup",
                "discord.audit_recovery",
                "tui_o_nightly_replay",
                "rate_limit.codex_footer_quota",
                "storage.project_files",
                "workspace_ops_alerts",
            ]
        );
    }
}
