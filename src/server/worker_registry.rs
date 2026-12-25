use anyhow::{Result, anyhow};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::config::Config;
use crate::services::discord::health::HealthRegistry;
use crate::services::routines::validate_routine_runtime_config;
use sqlx::PgPool;

use super::worker_recovery::WorkerLocalTerminalReason;
use crate::eventbus::{BatchBuffer, BroadcastTx};
use crate::services::cluster::node_registry::ClusterRuntime;

macro_rules! worker_event {
    ($level:ident, $spec:expr, $($rest:tt)+) => {{
        let spec = $spec;
        tracing::$level!(
            worker = spec.name,
            target = spec.target,
            observability_target = spec.target,
            kind = spec.kind.as_doc_str(),
            stage = spec.start_stage.as_doc_str(),
            order = spec.start_order,
            restart = spec.restart_policy.as_doc_str(),
            shutdown = spec.shutdown_policy.as_doc_str(),
            execution_scope = spec.execution_scope.as_doc_str(),
            owner = spec.owner,
            health = spec.health_owner,
            responsibility = spec.responsibility,
            notes = spec.notes,
            $($rest)+
        )
    }};
}

mod registry;
mod status;

#[cfg(test)]
use self::status::{
    LEADER_ONLY_WORKER_ACTIVE_COUNT, LEADER_ONLY_WORKER_LAST_SPAWN_UNIX_MS,
    LEADER_ONLY_WORKERS_STARTED,
};
use self::status::{
    LeaderOnlyWorkerEpoch, record_worker_local_terminal_signal, wait_until_leader_or_shutdown,
    wait_until_shutdown,
};
pub(crate) use self::status::{leader_only_worker_status_json, rate_limit_sync_active};

#[cfg(unix)]
type TranscriptContext = fn() -> Option<(std::path::PathBuf, std::path::PathBuf, Option<String>)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServerWorkerId {
    GithubSync,
    PolicyTick,
    RateLimitSync,
    MaintenanceScheduler,
    MessageOutbox,
    RemoteAgentMailbox,
    RemoteAgentMailboxSweep,
    Reminders,
    DelegationResultCards,
    SessionRotation,
    WsBatchFlusher,
    RoutineRuntime,
    RoutineExecution,
    ProjectPlanner,
    ProjectRunner,
    LocalMaintenance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkerKind {
    TokioTask,
    DedicatedThread,
    SpawnHelper,
}

impl WorkerKind {
    pub(crate) const fn as_doc_str(self) -> &'static str {
        match self {
            Self::TokioTask => "tokio::spawn",
            Self::DedicatedThread => "std::thread::spawn",
            Self::SpawnHelper => "spawn helper",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkerStartStage {
    AfterBootReconcile,
    AfterWebsocketBroadcast,
}

impl WorkerStartStage {
    pub(crate) const fn as_doc_str(self) -> &'static str {
        match self {
            Self::AfterBootReconcile => "after_boot_reconcile",
            Self::AfterWebsocketBroadcast => "after_websocket_broadcast",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkerRestartPolicy {
    SkipWhenDisabled,
    /// The worker future owns its retry/backoff loop and should only end during
    /// runtime shutdown. Leader-only Tokio workers re-enter on future exit after
    /// the next leader epoch; worker-local Tokio workers record a terminal
    /// supervision signal and do not auto-restart.
    LoopOwned,
    ManualProcessRestart,
}

impl WorkerRestartPolicy {
    pub(crate) const fn as_doc_str(self) -> &'static str {
        match self {
            Self::SkipWhenDisabled => "skip_when_disabled",
            Self::LoopOwned => "loop_owned",
            Self::ManualProcessRestart => "manual_process_restart",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkerShutdownPolicy {
    RuntimeShutdown,
    ProcessExit,
}

impl WorkerShutdownPolicy {
    pub(crate) const fn as_doc_str(self) -> &'static str {
        match self {
            Self::RuntimeShutdown => "runtime_shutdown",
            Self::ProcessExit => "process_exit",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkerExecutionScope {
    LeaderOnly,
    WorkerLocal,
}

impl WorkerExecutionScope {
    pub(crate) const fn as_doc_str(self) -> &'static str {
        match self {
            Self::LeaderOnly => "leader_only",
            Self::WorkerLocal => "worker_local",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WorkerSpec {
    id: ServerWorkerId,
    pub(crate) name: &'static str,
    pub(crate) kind: WorkerKind,
    pub(crate) target: &'static str,
    pub(crate) responsibility: &'static str,
    pub(crate) owner: &'static str,
    pub(crate) start_stage: WorkerStartStage,
    pub(crate) start_order: u8,
    pub(crate) restart_policy: WorkerRestartPolicy,
    pub(crate) shutdown_policy: WorkerShutdownPolicy,
    pub(crate) execution_scope: WorkerExecutionScope,
    pub(crate) health_owner: &'static str,
    pub(crate) notes: &'static str,
}

const DEFAULT_WORKER_SPEC: WorkerSpec = WorkerSpec {
    id: ServerWorkerId::GithubSync,
    name: "",
    kind: WorkerKind::TokioTask,
    target: "",
    responsibility: "",
    owner: "server::worker_registry",
    start_stage: WorkerStartStage::AfterBootReconcile,
    start_order: 0,
    restart_policy: WorkerRestartPolicy::LoopOwned,
    shutdown_policy: WorkerShutdownPolicy::RuntimeShutdown,
    execution_scope: WorkerExecutionScope::LeaderOnly,
    health_owner: "",
    notes: "",
};

macro_rules! worker_spec {
    (
        $id:ident => $name:expr, $target:expr, $order:expr;
        $responsibility:expr;
        $health_owner:expr;
        $notes:expr
        $(; $($field:ident: $value:expr),+ $(,)?)? $(;)?
    ) => {
        WorkerSpec {
            id: ServerWorkerId::$id,
            name: $name,
            target: $target,
            start_order: $order,
            responsibility: $responsibility,
            health_owner: $health_owner,
            notes: $notes,
            $($($field: $value,)+)?
            ..DEFAULT_WORKER_SPEC
        }
    };
}

pub(crate) const WORKER_SPECS: [WorkerSpec; 16] = [
    worker_spec!(
        GithubSync => "github_sync_loop", "github_sync_loop", 10;
        "Periodically sync enabled GitHub repos into the local tracker";
        "tracing logs and GitHub sync side effects";
        "Skipped when github.sync_interval_minutes <= 0 or gh CLI is unavailable";
        restart_policy: WorkerRestartPolicy::SkipWhenDisabled,
    ),
    worker_spec!(
        PolicyTick => "policy-tick", "policy_tick_loop", 20;
        "Run native session, SLO and memory maintenance";
        "Maintenance logs and memory health refresh";
        "Uses a dedicated current-thread Tokio runtime";
        kind: WorkerKind::DedicatedThread,
        restart_policy: WorkerRestartPolicy::ManualProcessRestart,
        shutdown_policy: WorkerShutdownPolicy::ProcessExit,
    ),
    worker_spec!(
        RateLimitSync => "rate_limit_sync_loop", "rate_limit_sync_loop", 30;
        "Refresh cached provider rate-limit data for dashboard APIs";
        "rate_limit_cache freshness and tracing logs";
        "Runs immediately on startup and then every 120 seconds";
    ),
    worker_spec!(
        MaintenanceScheduler => "maintenance_scheduler_loop", "maintenance::scheduler_loop", 35;
        "Run registered maintenance jobs on interval schedules";
        "kv_meta maintenance_job:* keys and tracing logs";
        "Static registry seeded with a noop heartbeat; first runs are staggered after startup";
    ),
    worker_spec!(
        MessageOutbox => "message_outbox_loop", "message_outbox_loop", 40;
        "Drain queued message_outbox rows through the in-process Discord delivery path";
        "message_outbox row state and delivery tracing";
        "Waits three seconds for Discord runtime readiness before polling with adaptive backoff";
    ),
    worker_spec!(
        RemoteAgentMailbox => "remote_agent_mailbox_loop", "adk_runtime::services::remote_agent_mailbox::run", 41;
        "Serve home-node loopback replies and register requests";
        "remote_agent_requests and tracing logs";
        "Runs only on the mailbox home node; wakes on PostgreSQL notification with a 60-second fallback";
        execution_scope: WorkerExecutionScope::WorkerLocal,
    ),
    worker_spec!(
        DelegationResultCards => "delegation_result_card_loop", "services::agents::delegation::result_card_loop_with_wakeup", 42;
        "Stage one message_outbox result card in the requesting channel for each ended delegation";
        "message_outbox rows keyed delegation-result:<origin> and tracing logs";
        "Reads committed receipts on startup, PostgreSQL notification and reconnect, with a 60-second fallback";
    ),
    worker_spec!(
        SessionRotation => "session_rotation_loop", "routes::agents_turn_target::rotation::advance::run", 43;
        "Clear a channel after its running turn ends and start the kept new_session handoff";
        "kv_meta rows keyed session-rotation:<channel>:<origin> and tracing logs";
        "Reads this node's kept handoffs at boot, on each deferred request and every two seconds while one waits";
        execution_scope: WorkerExecutionScope::WorkerLocal,
    ),
    worker_spec!(
        RemoteAgentMailboxSweep => "remote_agent_mailbox_sweep_loop", "adk_runtime::services::remote_agent_mailbox::sweep", 44;
        "Settle expired external agent requests and prune their content after seven days";
        "remote_agent_requests and tracing logs";
        "Wakes at the nearest expiry and on PostgreSQL notification, with a 60-second fallback";
    ),
    worker_spec!(
        RoutineRuntime => "routine-runtime", "routine_upkeep_loop", 55;
        "Seed and maintain scheduled routine state";
        "routine_runs row state and tracing logs";
        "Skipped when routines.enabled=false or postgres pool unavailable; \
         performs boot recovery of stale running runs before the tick loop starts";
        restart_policy: WorkerRestartPolicy::SkipWhenDisabled,
    ),
    worker_spec!(
        RoutineExecution => "routine-execution", "routine_execution_loop", 56;
        "Run scheduled routines assigned to this execution node";
        "routine_runs row state and tracing logs";
        "Skipped when routines.enabled=false or postgres pool unavailable";
        restart_policy: WorkerRestartPolicy::SkipWhenDisabled,
        execution_scope: WorkerExecutionScope::WorkerLocal,
    ),
    worker_spec!(
        ProjectPlanner => "project-planner", "services::project_engine::planner::planner_loop", 57;
        "Reserve ready project stages, start agent turns, post decisions and settle ended ones";
        "stage_runs row state and tracing logs";
        "Runs on startup, PostgreSQL notification and the next due time, with a 60-second fallback";
    ),
    worker_spec!(
        ProjectRunner => "project-runner", "services::project_engine::planner::runner_loop", 58;
        "Consume reserved project runs on this node and call their registered tools and lanes";
        "stage_runs row state and tracing logs";
        "Runs on startup, PostgreSQL notification and the next due time, with a 60-second fallback";
        execution_scope: WorkerExecutionScope::WorkerLocal,
    ),
    worker_spec!(
        Reminders => "reminders-sync", "services::reminders::worker::run", 59;
        "Synchronize private dashboard tasks on the designated Mac with Reminders access";
        "my_task_sync availability and durable command state";
        "Requires a designated worker, screen session, and Reminders Full Access; wakes on changes with a 300-second reconciliation fallback";
        execution_scope: WorkerExecutionScope::WorkerLocal,
    ),
    worker_spec!(
        LocalMaintenance => "local_maintenance_scheduler_loop", "maintenance::scheduler_loop", 68;
        "Run the worker-local maintenance jobs that clean this node's own files";
        "kv_meta maintenance_job:<job>:<host>:* keys and tracing logs";
        "Runs on each cluster node; run records are keyed by host so nodes never defer each other";
        execution_scope: WorkerExecutionScope::WorkerLocal,
    ),
    worker_spec!(
        WsBatchFlusher => "spawn_batch_flusher", "ws::spawn_batch_flusher", 70;
        "Flush deduplicated websocket events into the shared broadcast channel";
        "websocket broadcast throughput and tracing logs";
        "Starts after the broadcast sender exists because it owns the shared batch buffer";
        kind: WorkerKind::SpawnHelper,
        start_stage: WorkerStartStage::AfterWebsocketBroadcast,
        execution_scope: WorkerExecutionScope::WorkerLocal,
    ),
];

enum WorkerHandle {
    Tokio {
        _handle: tokio::task::JoinHandle<()>,
    },
    Thread {
        _handle: std::thread::JoinHandle<()>,
    },
    SpawnHelper,
}

/// #5142 D-4 / r5: test-only record of the `HealthRegistry` the spawned
/// `policy-tick` thread actually captured.
///
///
/// Rounds 3 and 4 pinned this with a source guard that asserted on the text of
/// the call site. A single adjacent line defeated it — re-binding
/// `tick_health_registry` to `None` after the correct assignment left both the
/// positive and the negative string assertion satisfied while the thread
/// captured `None` (#5142 r5, mutation S2). This records the pointer identity of
/// what the thread really closed over, so the assertion is about the value that
/// reaches the tick rather than about the characters in this file.
///
/// The recorded value is a raw address used only for identity comparison; it is
/// never dereferenced, and the test holds its own `Arc` for the whole
/// comparison so the address cannot be reused.
#[cfg(test)]
fn policy_tick_captured_slot() -> &'static Mutex<Option<Option<usize>>> {
    static SLOT: OnceLock<Mutex<Option<Option<usize>>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

#[cfg(test)]
fn reset_policy_tick_captured_registry() {
    *policy_tick_captured_slot()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = None;
}

#[cfg(test)]
fn record_policy_tick_captured_registry(registry: Option<usize>) {
    *policy_tick_captured_slot()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = Some(registry);
}

/// `None` until the spawned tick thread reaches its first statement; then
/// `Some(None)` for a tick started without a registry, or `Some(Some(addr))` for
/// the registry it captured.
#[cfg(test)]
fn policy_tick_captured_registry() -> Option<Option<usize>> {
    *policy_tick_captured_slot()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

struct RunningWorker {
    spec: WorkerSpec,
    _handle: WorkerHandle,
}

pub(crate) struct SupervisedWorkerRegistry {
    config: Config,
    health_registry: Option<Arc<HealthRegistry>>,
    pg_pool: Option<Arc<PgPool>>,
    cluster_runtime: ClusterRuntime,
    #[cfg(unix)]
    pub(super) transcript_context: TranscriptContext,
    shutdown: Arc<AtomicBool>,
    running: Vec<RunningWorker>,
}

impl Drop for SupervisedWorkerRegistry {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
    }
}

// #2202 regression guard. Verifies that `supervise_leader_tokio_worker` re-spawns
// the underlying worker future after a lease takeover (leader=true → false → true),
// which is the contract the PR #2115 fix introduced. Without it, leader-only
// workers like `routine-runtime` go dormant on the new leader until dcserver
// restart.
#[cfg(test)]
mod leader_takeover_tests {
    use super::{
        ClusterRuntime, LEADER_ONLY_WORKER_ACTIVE_COUNT, LEADER_ONLY_WORKER_LAST_SPAWN_UNIX_MS,
        LEADER_ONLY_WORKERS_STARTED, SupervisedWorkerRegistry, WORKER_SPECS, WorkerExecutionScope,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    #[tokio::test]
    async fn committed_delegation_wakes_idle_publisher_and_stages_one_card_pg() {
        use crate::db::agents::insert_agent_channels_for_tests as seed_agent;
        use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
        use crate::services::agents::delegation::{
            DelegationTerms, handoff_origin, publish_result_cards, record_target,
            result_card_loop_with_wakeup,
        };
        use crate::services::agents::input_result::metadata_receipt_origins;
        use crate::services::discord::pg_wakeup::{FALLBACK, Topic, subscribe};
        use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};
        use futures::FutureExt;

        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let origin = "dlg:7000001:0123456789abcdef:worker-a";
        let caller = "late-caller";
        seed_agent(&pool, "requester", Some("7000002"), None).await;
        let mut pending = handoff_origin(
            &pool,
            "requester",
            "worker-a",
            true,
            Some(caller),
            None,
            None,
        )
        .await
        .unwrap();
        let metadata = pending.metadata.as_ref();
        let terms = DelegationTerms::default();
        record_target(&pool, metadata, 7_340_901, &terms, pending.route.as_mut())
            .await
            .unwrap();
        let mut origins = metadata_receipt_origins(metadata).collect::<Vec<_>>();
        origins.push(origin.to_owned());
        let receipt = TurnReceipt {
            turn_id: "discord:7340901:1",
            channel_id: "7340901",
            agent_id: Some("worker-a"),
            provider: "antigravity",
            session_key: None,
            started_at: None,
            consumed_origin_ids: &origins,
            outcome: TerminalOutcome::Cancelled,
            confirmed_at: chrono::Utc::now(),
        };
        let mut wakeup = subscribe(&pool, Topic::DelegationResult);
        await_within(wakeup.changed(), WAIT_CAP).await;
        let (ready, idle) = tokio::sync::oneshot::channel();
        let wakeups = async move {
            ready.send(()).unwrap();
            wakeup.into_stream()
        }
        .flatten_stream();
        let cards = || async {
            sqlx::query_as::<_, (i64, String, String)>(
                "SELECT id, target, dedupe_key FROM message_outbox
                 WHERE reason_code = 'delegation.result' ORDER BY id",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        };
        let wait_for_cards = async |expected: usize| {
            poll_within(
                async || {
                    let rows = cards().await;
                    if rows.len() < expected {
                        Err(format!("expected {expected} result cards, got {rows:?}"))
                    } else {
                        Ok(rows)
                    }
                },
                Duration::from_secs(1),
                "confirmed delegation must wake the idle worker before fallback",
            )
            .await
            .unwrap()
        };
        let confirm = async {
            await_within(idle, WAIT_CAP).await.unwrap();
            assert!(cards().await.is_empty());
            record_turn_receipt(&pool, &receipt).await.unwrap();
            let minted = wait_for_cards(1).await;
            assert_eq!(minted.len(), 1);
            assert_eq!(minted[0].1, "channel:7000001");
            assert_eq!(minted[0].2, format!("delegation-result:{origin}"));
            pending.route.unwrap().commit().await.unwrap();
            let both = wait_for_cards(2).await;
            assert_eq!(both[0], minted[0]);
            both
        };
        let staged = tokio::select! {
            () = result_card_loop_with_wakeup(pool.clone(), None, wakeups, FALLBACK) => panic!("publisher exited"),
            rows = confirm => rows,
        };
        assert_eq!(staged.len(), 2);
        assert_eq!(staged[1].1, "channel:7000002");
        assert_eq!(staged[1].2, format!("delegation-result:{caller}"));
        record_turn_receipt(&pool, &receipt).await.unwrap();
        publish_result_cards(&pool, None).await.unwrap();
        assert_eq!(cards().await, staged);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn worker_profile_starts_local_workers_without_spawning_leader_waiters() {
        fn assert_sync_signature<F>(_: fn(Arc<sqlx::PgPool>, u64) -> F)
        where
            F: std::future::Future<Output = ()> + Send + 'static,
        {
        }
        assert_sync_signature(super::super::github_sync::github_sync_loop);

        let dir = tempfile::tempdir().unwrap();
        let mut config = crate::config::Config::default();
        config.cluster.runtime_profile = crate::config::RuntimeProfile::Runner;
        config.data.dir = dir.path().join("data");
        let pool = sqlx::PgPool::connect_lazy("postgres://fixture@127.0.0.1:1/unused").unwrap();
        let mut registry = SupervisedWorkerRegistry::new(
            config,
            None,
            Some(Arc::new(pool)),
            ClusterRuntime::for_test_with_leader(Arc::new(AtomicBool::new(true))),
        );
        for spec in WORKER_SPECS
            .into_iter()
            .filter(|s| s.execution_scope == WorkerExecutionScope::LeaderOnly)
        {
            assert!(registry.start_worker(spec, None).unwrap().is_none());
        }
        assert!(
            registry.running.is_empty(),
            "no leader tasks or threads, even if leadership flips"
        );
        let spec = WORKER_SPECS
            .into_iter()
            .find(|s| s.id == super::ServerWorkerId::WsBatchFlusher)
            .unwrap();
        assert!(
            registry
                .start_worker(spec, Some(crate::eventbus::new_broadcast()))
                .unwrap()
                .is_some()
        );
        assert_eq!(registry.running.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn an_idle_mailbox_sleeps_until_a_request_or_its_expiry_pg() {
        use crate::services::discord::herdr_terminate::route_tests;
        use crate::test_support::wait::{WAIT_CAP, await_within};
        use adk_runtime::services::remote_agent_mailbox::{NewRequest, accept, install};
        use axum::{Router, http::StatusCode, routing::post};
        use tokio::{net::TcpListener, sync::mpsc, time::timeout};

        if !route_tests::in_child(concat!(
            module_path!(),
            "::an_idle_mailbox_sleeps_until_a_request_or_its_expiry_pg"
        )) {
            return;
        }
        route_tests::current_thread().block_on(async {
            let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            let (read, mut reads) = mpsc::unbounded_channel();
            let measured = sqlx::postgres::PgPoolOptions::new()
                .before_acquire(move |_, _| {
                    let _ = read.send(());
                    Box::pin(async { Ok(true) })
                })
                .connect_with((*pool.connect_options()).clone())
                .await
                .unwrap();
            let register = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let replies = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut config = crate::config::Config::default();
            config.remote_agents = serde_json::from_value(serde_json::json!({"mailbox": {
                "home_node": "single-node",
                "register": register.local_addr().unwrap(),
                "replies": replies.local_addr().unwrap(),
            }}))
            .unwrap();
            drop(replies);
            install(&config, true, true);
            let (sent, mut requests) = mpsc::unbounded_channel();
            let driver = Router::new().route(
                "/requests",
                post(move || {
                    let _ = sent.send(());
                    async { StatusCode::ACCEPTED }
                }),
            );
            let driver = tokio::spawn(async move { axum::serve(register, driver).await.unwrap() });
            let mut registry = SupervisedWorkerRegistry::new(
                config.clone(),
                None,
                Some(Arc::new(measured.clone())),
                ClusterRuntime::for_test_with_leader(Arc::new(AtomicBool::new(true))),
            );
            for spec in WORKER_SPECS
                .into_iter()
                .filter(|spec| spec.name.starts_with("remote_agent_mailbox"))
            {
                registry.start_worker(spec, None).unwrap();
            }
            let quiet = Duration::from_secs(4);
            await_within(reads.recv(), WAIT_CAP).await.unwrap();
            await_within(
                async { while timeout(quiet, reads.recv()).await.is_ok() {} },
                WAIT_CAP,
            )
            .await;

            let mailbox = config.remote_agents.mailbox.as_ref().unwrap();
            let request = NewRequest {
                discord_message_id: 1_500_000_000_000_000_001,
                origin_guild_id: 10,
                origin_channel_id: 20,
                reply_bot_identity: 30,
                service: "pilot",
                mailbox,
                text: "which day?",
                timeout_secs: 2,
            };
            let expiry = tokio::time::Instant::now() + Duration::from_secs(3);
            accept(&pool, request).await.unwrap();
            await_within(requests.recv(), Duration::from_secs(1))
                .await
                .unwrap();
            let notices = async || {
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM message_outbox WHERE reason_code='remote_agent.timeout'",
                )
                .fetch_one(&pool)
                .await
                .unwrap()
            };
            crate::test_support::wait::poll_within(
                async || match notices().await {
                    0 => Err("no expiry notice".to_owned()),
                    _ => Ok(()),
                },
                expiry.saturating_duration_since(tokio::time::Instant::now()),
                "the expiry notice goes out when the request expires",
            )
            .await
            .unwrap();
            await_within(
                async { while timeout(quiet, reads.recv()).await.is_ok() {} },
                WAIT_CAP,
            )
            .await;
            assert_eq!(notices().await, 1);
            assert!(requests.try_recv().is_err());
            driver.abort();
            drop(registry);
            measured.close().await;
            pool.close().await;
            db.drop().await;
        });
    }

    /// Without leadership only a worker-local maintenance loop reaches the record store.
    #[tokio::test]
    async fn local_maintenance_starts_on_a_node_without_leadership() {
        let store = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("postgres://fixture@{}/unused", store.local_addr().unwrap());
        let config = crate::config::Config::default();
        let mut registry = SupervisedWorkerRegistry::new(
            config,
            None,
            Some(Arc::new(
                sqlx::Pool::<sqlx::Postgres>::connect_lazy(&url).unwrap(),
            )),
            ClusterRuntime::for_test_with_leader(Arc::new(AtomicBool::new(false))),
        );
        for spec in WORKER_SPECS
            .into_iter()
            .filter(|spec| spec.target == "maintenance::scheduler_loop")
        {
            registry.start_worker(spec, None).unwrap();
        }
        let cap = crate::test_support::wait::WAIT_CAP;
        crate::test_support::wait::await_within(store.accept(), cap)
            .await
            .unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_project_workers_carry_a_stage_from_reservation_to_its_result_pg() {
        use crate::config::test_env_lock::acquire_shared_test_env_lock;
        use crate::config_live_reload::{install, test_live_guard};
        use crate::db::projects::{ProjectInput, ProjectStatus, create, items, runs};
        use crate::test_support::wait::{WAIT_CAP, poll_within};
        use std::os::unix::fs::PermissionsExt;

        let _live = test_live_guard(acquire_shared_test_env_lock());
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        let worker = root.path().join("worker.py");
        let text = include_str!("../../tests/fixtures/pipeline/worker.py");
        std::fs::write(&worker, text).unwrap();
        std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o755)).unwrap();
        let source = include_str!("../../tests/fixtures/pipeline/loop.yaml");
        let mut source: serde_json::Value = serde_yaml::from_str(source).unwrap();
        let mut config = crate::config::Config::default();
        source["workspaces"]["lab"]["tools_dir"] = serde_json::json!(root.path());
        config.workspaces = serde_json::from_value(source["workspaces"].take()).unwrap();
        install(config.clone());
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let project = ProjectInput {
            id: "code".to_owned(),
            name: "code".to_owned(),
            workspace_id: "lab".to_owned(),
            status: ProjectStatus::Active,
            ..Default::default()
        };
        let stage = serde_json::json!({
            "id": "land", "name": "착지", "run": {"tool": "land"}, "outputs": {"main": "data"}});
        let pipeline = serde_json::json!({"pipeline": "code", "stages": [stage]});
        create(&pool, &project, &pipeline, "tester").await.unwrap();
        let item = serde_json::json!({
            "id": "fix", "title": "고침", "priority": "1",
            "acceptance": [{"id": "done", "text": "된다"}]});
        let item = serde_json::from_value(item).unwrap();
        let item = items::create(&pool, "code", item, "tester").await;
        item.unwrap();

        let cluster = ClusterRuntime::for_test_with_leader(Arc::new(AtomicBool::new(true)));
        let node = cluster.instance_id().to_owned();
        let held = Some(Arc::new(pool.clone()));
        let mut registry = SupervisedWorkerRegistry::new(config, None, held, cluster);
        for spec in WORKER_SPECS {
            use super::ServerWorkerId::{ProjectPlanner, ProjectRunner};
            if matches!(spec.id, ProjectPlanner | ProjectRunner) {
                registry.start_worker(spec, None).unwrap();
            }
        }
        assert_eq!(registry.running.len(), 2);
        let settled = async || {
            let runs = runs::since(&pool, None, None).await.unwrap();
            let done = runs.len() == 1 && !runs[0].open();
            done.then(|| runs[0].clone()).ok_or(format!("{runs:?}"))
        };
        let run = poll_within(settled, WAIT_CAP, "a settled run").await;
        let run = run.unwrap();
        assert_eq!(run.outcome, Some(crate::domain::pipeline::Outcome::Passed));
        assert_eq!(run.node_id, Some(node));
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn policy_tick_thread_captures_the_process_health_registry() {
        let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());

        let captured = spawn_policy_tick_and_capture(Some(registry.clone())).await;
        assert_eq!(
            captured,
            Some(Some(Arc::as_ptr(&registry) as usize)),
            "the policy-tick thread must close over the process health registry"
        );

        // Standalone / no-Discord mode (`launch.rs` passes `None` to
        // `server::run`) legitimately has no registry, and must stay `None`
        // rather than fabricate one.
        assert_eq!(
            spawn_policy_tick_and_capture(None).await,
            Some(None),
            "a process with no registry must not invent one for the tick"
        );
    }

    /// Start the real `policy-tick` worker with `health_registry` and return what
    /// `policy_tick_captured_registry` saw the spawned thread capture.
    async fn spawn_policy_tick_and_capture(
        health_registry: Option<Arc<crate::services::discord::health::HealthRegistry>>,
    ) -> Option<Option<usize>> {
        super::reset_policy_tick_captured_registry();

        let config = crate::config::Config::default();
        // `start_worker` only requires the pool to exist. Nothing here issues a
        // query, and the address is deliberately unroutable so a regression that
        // did issue one could never reach a real PostgreSQL server.
        let pg_pool = sqlx::Pool::<sqlx::Postgres>::connect_lazy(
            "postgres://agentdesk-test@127.0.0.1:1/agentdesk-policy-tick-probe",
        )
        .expect("build a lazy pool");
        let cluster_runtime =
            ClusterRuntime::for_test_with_leader(Arc::new(AtomicBool::new(false)));

        let mut worker_registry = SupervisedWorkerRegistry::new(
            config,
            health_registry,
            Some(Arc::new(pg_pool)),
            cluster_runtime,
        );
        // Stop the thread at its first leader check, after it has recorded what
        // it captured but before it touches the pool.
        worker_registry.shutdown.store(true, Ordering::Release);
        worker_registry
            .start_worker(policy_tick_spec(), None)
            .expect("start the policy-tick worker");

        crate::test_support::wait::poll_within(
            async || {
                super::policy_tick_captured_registry().ok_or_else(|| {
                    "policy-tick thread has not captured the process health registry".into()
                })
            },
            Duration::from_secs(2),
            "policy-tick registry capture",
        )
        .await
        .ok()
    }

    fn policy_tick_spec() -> super::WorkerSpec {
        WORKER_SPECS
            .iter()
            .copied()
            .find(|spec| spec.name == "policy-tick")
            .expect("the policy-tick worker spec is registered")
    }

    fn leader_only_spec_for_test() -> super::WorkerSpec {
        WORKER_SPECS
            .iter()
            .copied()
            .find(|spec| spec.execution_scope == WorkerExecutionScope::LeaderOnly)
            .expect("at least one leader-only worker spec is registered")
    }

    #[tokio::test(start_paused = true)]
    async fn supervisor_respawns_worker_after_lease_takeover() {
        // Reset the globals the supervisor mutates so this test stays
        // deterministic regardless of other tests in the binary.
        LEADER_ONLY_WORKERS_STARTED.store(false, Ordering::Release);
        LEADER_ONLY_WORKER_ACTIVE_COUNT.store(0, Ordering::Release);
        LEADER_ONLY_WORKER_LAST_SPAWN_UNIX_MS.store(0, Ordering::Release);

        let leader_active = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));
        let runtime = ClusterRuntime::for_test_with_leader(leader_active.clone());
        let spawn_count = Arc::new(AtomicUsize::new(0));
        let tick = Arc::new(tokio::sync::Notify::new());
        let tick_count = Arc::new(AtomicUsize::new(0));
        let spec = leader_only_spec_for_test();

        let supervisor_count = spawn_count.clone();
        let worker_tick = tick.clone();
        let worker_tick_count = tick_count.clone();
        let supervisor = tokio::spawn(SupervisedWorkerRegistry::supervise_leader_tokio_worker(
            spec,
            runtime,
            shutdown.clone(),
            move || {
                let counter = supervisor_count.clone();
                let tick = worker_tick.clone();
                let tick_count = worker_tick_count.clone();
                async move {
                    counter.fetch_add(1, Ordering::Release);
                    tick.notified().await;
                    tick_count.fetch_add(1, Ordering::Release);
                    // Park so the supervisor only re-spawns on a leader flip,
                    // not because the worker future returned on its own.
                    std::future::pending::<()>().await;
                }
            },
        ));

        // Not leader yet → supervisor blocks in wait_until_leader.
        tokio::time::advance(Duration::from_secs(3)).await;
        tokio::task::yield_now().await;
        assert_eq!(spawn_count.load(Ordering::Acquire), 0);

        // Acquire leadership → supervisor must spawn the worker.
        leader_active.store(true, Ordering::Release);
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::task::yield_now().await;
        assert_eq!(
            spawn_count.load(Ordering::Acquire),
            1,
            "worker future should run as soon as leadership is acquired"
        );
        assert!(LEADER_ONLY_WORKERS_STARTED.load(Ordering::Acquire));
        assert_eq!(LEADER_ONLY_WORKER_ACTIVE_COUNT.load(Ordering::Acquire), 1);

        // Lose leadership → supervisor self-fences the worker.
        leader_active.store(false, Ordering::Release);
        tick.notify_one();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            tick_count.load(Ordering::Acquire),
            0,
            "a worker woken after fencing cannot start a tick before the supervisor sees the loss"
        );
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::task::yield_now().await;
        assert_eq!(LEADER_ONLY_WORKER_ACTIVE_COUNT.load(Ordering::Acquire), 0);

        // Lease takeover: regain leadership while supervisor is in the
        // post-loss 5s cooldown. The supervisor must re-enter the spawn loop.
        leader_active.store(true, Ordering::Release);
        // 5s cooldown + 1s poll interval + jitter buffer.
        tokio::time::advance(Duration::from_secs(8)).await;
        tokio::task::yield_now().await;
        assert_eq!(
            spawn_count.load(Ordering::Acquire),
            2,
            "worker must re-spawn after lease takeover (regression guard for #2202)"
        );
        assert_eq!(LEADER_ONLY_WORKER_ACTIVE_COUNT.load(Ordering::Acquire), 1);

        shutdown.store(true, Ordering::Release);
        // Let the supervisor observe shutdown on its next poll tick and exit.
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::task::yield_now().await;
        let _ = tokio::time::timeout(Duration::from_secs(2), supervisor).await;
    }

    #[test]
    fn reminders_worker_requires_matching_owner_node_and_capability() {
        use crate::config::RemindersConfig;
        use crate::services::reminders::worker_config;

        let mut config = crate::config::Config::default();
        config.cluster.enabled = true;
        config.discord.owner_id = Some(42);
        config.integrations.reminders = Some(RemindersConfig {
            owner_id: "42".to_owned(),
            worker_instance_id: "fixture-mac".to_owned(),
            bridge_path: "/fixture/RemindersBridge".into(),
            command_marker_verified: false,
        });
        assert!(worker_config(&config, "fixture-mac").is_none());
        config
            .cluster
            .capabilities
            .insert("reminders".to_owned(), serde_json::json!(true));
        assert_eq!(
            worker_config(&config, "fixture-mac").is_some(),
            cfg!(target_os = "macos")
        );
        assert!(worker_config(&config, "other-node").is_none());
        config.discord.owner_id = Some(43);
        assert!(worker_config(&config, "fixture-mac").is_none());
    }

    #[test]
    fn worker_specs_preserve_exact_order_and_metadata() {
        use super::{
            ServerWorkerId, WorkerKind, WorkerRestartPolicy, WorkerShutdownPolicy, WorkerStartStage,
        };

        let actual: Vec<_> = WORKER_SPECS
            .iter()
            .map(|spec| {
                assert_eq!(spec.owner, "server::worker_registry");
                (
                    spec.id,
                    spec.name,
                    spec.target,
                    spec.start_order,
                    spec.start_stage,
                    spec.kind,
                    spec.restart_policy,
                    spec.shutdown_policy,
                    spec.execution_scope,
                )
            })
            .collect();

        let expected = vec![
            (
                ServerWorkerId::GithubSync,
                "github_sync_loop",
                "github_sync_loop",
                10,
                WorkerStartStage::AfterBootReconcile,
                WorkerKind::TokioTask,
                WorkerRestartPolicy::SkipWhenDisabled,
                WorkerShutdownPolicy::RuntimeShutdown,
                WorkerExecutionScope::LeaderOnly,
            ),
            (
                ServerWorkerId::PolicyTick,
                "policy-tick",
                "policy_tick_loop",
                20,
                WorkerStartStage::AfterBootReconcile,
                WorkerKind::DedicatedThread,
                WorkerRestartPolicy::ManualProcessRestart,
                WorkerShutdownPolicy::ProcessExit,
                WorkerExecutionScope::LeaderOnly,
            ),
            (
                ServerWorkerId::RateLimitSync,
                "rate_limit_sync_loop",
                "rate_limit_sync_loop",
                30,
                WorkerStartStage::AfterBootReconcile,
                WorkerKind::TokioTask,
                WorkerRestartPolicy::LoopOwned,
                WorkerShutdownPolicy::RuntimeShutdown,
                WorkerExecutionScope::LeaderOnly,
            ),
            (
                ServerWorkerId::MaintenanceScheduler,
                "maintenance_scheduler_loop",
                "maintenance::scheduler_loop",
                35,
                WorkerStartStage::AfterBootReconcile,
                WorkerKind::TokioTask,
                WorkerRestartPolicy::LoopOwned,
                WorkerShutdownPolicy::RuntimeShutdown,
                WorkerExecutionScope::LeaderOnly,
            ),
            (
                ServerWorkerId::MessageOutbox,
                "message_outbox_loop",
                "message_outbox_loop",
                40,
                WorkerStartStage::AfterBootReconcile,
                WorkerKind::TokioTask,
                WorkerRestartPolicy::LoopOwned,
                WorkerShutdownPolicy::RuntimeShutdown,
                WorkerExecutionScope::LeaderOnly,
            ),
            (
                ServerWorkerId::RemoteAgentMailbox,
                "remote_agent_mailbox_loop",
                "adk_runtime::services::remote_agent_mailbox::run",
                41,
                WorkerStartStage::AfterBootReconcile,
                WorkerKind::TokioTask,
                WorkerRestartPolicy::LoopOwned,
                WorkerShutdownPolicy::RuntimeShutdown,
                WorkerExecutionScope::WorkerLocal,
            ),
            (
                ServerWorkerId::DelegationResultCards,
                "delegation_result_card_loop",
                "services::agents::delegation::result_card_loop_with_wakeup",
                42,
                WorkerStartStage::AfterBootReconcile,
                WorkerKind::TokioTask,
                WorkerRestartPolicy::LoopOwned,
                WorkerShutdownPolicy::RuntimeShutdown,
                WorkerExecutionScope::LeaderOnly,
            ),
            (
                ServerWorkerId::SessionRotation,
                "session_rotation_loop",
                "routes::agents_turn_target::rotation::advance::run",
                43,
                WorkerStartStage::AfterBootReconcile,
                WorkerKind::TokioTask,
                WorkerRestartPolicy::LoopOwned,
                WorkerShutdownPolicy::RuntimeShutdown,
                WorkerExecutionScope::WorkerLocal,
            ),
            (
                ServerWorkerId::RemoteAgentMailboxSweep,
                "remote_agent_mailbox_sweep_loop",
                "adk_runtime::services::remote_agent_mailbox::sweep",
                44,
                WorkerStartStage::AfterBootReconcile,
                WorkerKind::TokioTask,
                WorkerRestartPolicy::LoopOwned,
                WorkerShutdownPolicy::RuntimeShutdown,
                WorkerExecutionScope::LeaderOnly,
            ),
            (
                ServerWorkerId::RoutineRuntime,
                "routine-runtime",
                "routine_upkeep_loop",
                55,
                WorkerStartStage::AfterBootReconcile,
                WorkerKind::TokioTask,
                WorkerRestartPolicy::SkipWhenDisabled,
                WorkerShutdownPolicy::RuntimeShutdown,
                WorkerExecutionScope::LeaderOnly,
            ),
            (
                ServerWorkerId::RoutineExecution,
                "routine-execution",
                "routine_execution_loop",
                56,
                WorkerStartStage::AfterBootReconcile,
                WorkerKind::TokioTask,
                WorkerRestartPolicy::SkipWhenDisabled,
                WorkerShutdownPolicy::RuntimeShutdown,
                WorkerExecutionScope::WorkerLocal,
            ),
            (
                ServerWorkerId::ProjectPlanner,
                "project-planner",
                "services::project_engine::planner::planner_loop",
                57,
                WorkerStartStage::AfterBootReconcile,
                WorkerKind::TokioTask,
                WorkerRestartPolicy::LoopOwned,
                WorkerShutdownPolicy::RuntimeShutdown,
                WorkerExecutionScope::LeaderOnly,
            ),
            (
                ServerWorkerId::ProjectRunner,
                "project-runner",
                "services::project_engine::planner::runner_loop",
                58,
                WorkerStartStage::AfterBootReconcile,
                WorkerKind::TokioTask,
                WorkerRestartPolicy::LoopOwned,
                WorkerShutdownPolicy::RuntimeShutdown,
                WorkerExecutionScope::WorkerLocal,
            ),
            (
                ServerWorkerId::Reminders,
                "reminders-sync",
                "services::reminders::worker::run",
                59,
                WorkerStartStage::AfterBootReconcile,
                WorkerKind::TokioTask,
                WorkerRestartPolicy::LoopOwned,
                WorkerShutdownPolicy::RuntimeShutdown,
                WorkerExecutionScope::WorkerLocal,
            ),
            (
                ServerWorkerId::LocalMaintenance,
                "local_maintenance_scheduler_loop",
                "maintenance::scheduler_loop",
                68,
                WorkerStartStage::AfterBootReconcile,
                WorkerKind::TokioTask,
                WorkerRestartPolicy::LoopOwned,
                WorkerShutdownPolicy::RuntimeShutdown,
                WorkerExecutionScope::WorkerLocal,
            ),
            (
                ServerWorkerId::WsBatchFlusher,
                "spawn_batch_flusher",
                "ws::spawn_batch_flusher",
                70,
                WorkerStartStage::AfterWebsocketBroadcast,
                WorkerKind::SpawnHelper,
                WorkerRestartPolicy::LoopOwned,
                WorkerShutdownPolicy::RuntimeShutdown,
                WorkerExecutionScope::WorkerLocal,
            ),
        ];

        assert_eq!(actual, expected);
    }
}
