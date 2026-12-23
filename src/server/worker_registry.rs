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
    DelegationResultCards,
    WsBatchFlusher,
    RoutineRuntime,
    RoutineExecution,
    ProjectPlanner,
    ProjectRunner,
    SessionDiscovery,
    WatcherSupervisor,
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
pub(crate) struct WorkerRestartBudget {
    pub(crate) max_restarts: u32,
    pub(crate) window: Duration,
    pub(crate) initial_backoff: Duration,
    pub(crate) max_backoff: Duration,
}

pub(crate) const DEFAULT_WORKER_LOCAL_RESTART_BUDGET: WorkerRestartBudget = WorkerRestartBudget {
    max_restarts: 5,
    window: Duration::from_secs(600),
    initial_backoff: Duration::from_secs(1),
    max_backoff: Duration::from_secs(60),
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkerRestartPolicy {
    SkipWhenDisabled,
    /// The worker future owns its retry/backoff loop and should only end during
    /// runtime shutdown. Leader-only Tokio workers re-enter on future exit after
    /// the next leader epoch; worker-local Tokio workers record a terminal
    /// supervision signal and do not auto-restart.
    LoopOwned,
    RestartableWithBudget(WorkerRestartBudget),
    ManualProcessRestart,
}

impl WorkerRestartPolicy {
    pub(crate) const fn as_doc_str(self) -> &'static str {
        match self {
            Self::SkipWhenDisabled => "skip_when_disabled",
            Self::LoopOwned => "loop_owned",
            Self::RestartableWithBudget(_) => "restartable_with_budget",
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

pub(crate) const WORKER_SPECS: [WorkerSpec; 15] = [
    WorkerSpec {
        id: ServerWorkerId::GithubSync,
        name: "github_sync_loop",
        kind: WorkerKind::TokioTask,
        target: "github_sync_loop",
        responsibility: "Periodically sync enabled GitHub repos into the local tracker",
        owner: "server::worker_registry",
        start_stage: WorkerStartStage::AfterBootReconcile,
        start_order: 10,
        restart_policy: WorkerRestartPolicy::SkipWhenDisabled,
        shutdown_policy: WorkerShutdownPolicy::RuntimeShutdown,
        execution_scope: WorkerExecutionScope::LeaderOnly,
        health_owner: "tracing logs and GitHub sync side effects",
        notes: "Skipped when github.sync_interval_minutes <= 0 or gh CLI is unavailable",
    },
    WorkerSpec {
        id: ServerWorkerId::PolicyTick,
        name: "policy-tick",
        kind: WorkerKind::DedicatedThread,
        target: "policy_tick_loop",
        responsibility: "Run native session, SLO and memory maintenance",
        owner: "server::worker_registry",
        start_stage: WorkerStartStage::AfterBootReconcile,
        start_order: 20,
        restart_policy: WorkerRestartPolicy::ManualProcessRestart,
        shutdown_policy: WorkerShutdownPolicy::ProcessExit,
        execution_scope: WorkerExecutionScope::LeaderOnly,
        health_owner: "Maintenance logs and memory health refresh",
        notes: "Uses a dedicated current-thread Tokio runtime",
    },
    WorkerSpec {
        id: ServerWorkerId::RateLimitSync,
        name: "rate_limit_sync_loop",
        kind: WorkerKind::TokioTask,
        target: "rate_limit_sync_loop",
        responsibility: "Refresh cached provider rate-limit data for dashboard APIs",
        owner: "server::worker_registry",
        start_stage: WorkerStartStage::AfterBootReconcile,
        start_order: 30,
        restart_policy: WorkerRestartPolicy::LoopOwned,
        shutdown_policy: WorkerShutdownPolicy::RuntimeShutdown,
        execution_scope: WorkerExecutionScope::LeaderOnly,
        health_owner: "rate_limit_cache freshness and tracing logs",
        notes: "Runs immediately on startup and then every 120 seconds",
    },
    WorkerSpec {
        id: ServerWorkerId::MaintenanceScheduler,
        name: "maintenance_scheduler_loop",
        kind: WorkerKind::TokioTask,
        target: "maintenance::scheduler_loop",
        responsibility: "Run registered maintenance jobs on interval schedules",
        owner: "server::worker_registry",
        start_stage: WorkerStartStage::AfterBootReconcile,
        start_order: 35,
        restart_policy: WorkerRestartPolicy::LoopOwned,
        shutdown_policy: WorkerShutdownPolicy::RuntimeShutdown,
        execution_scope: WorkerExecutionScope::LeaderOnly,
        health_owner: "kv_meta maintenance_job:* keys and tracing logs",
        notes: "Static registry seeded with a noop heartbeat; first runs are staggered after startup",
    },
    WorkerSpec {
        id: ServerWorkerId::MessageOutbox,
        name: "message_outbox_loop",
        kind: WorkerKind::TokioTask,
        target: "message_outbox_loop",
        responsibility: "Drain queued message_outbox rows through the in-process Discord delivery path",
        owner: "server::worker_registry",
        start_stage: WorkerStartStage::AfterBootReconcile,
        start_order: 40,
        restart_policy: WorkerRestartPolicy::LoopOwned,
        shutdown_policy: WorkerShutdownPolicy::RuntimeShutdown,
        execution_scope: WorkerExecutionScope::LeaderOnly,
        health_owner: "message_outbox row state and delivery tracing",
        notes: "Waits three seconds for Discord runtime readiness before polling with adaptive backoff",
    },
    WorkerSpec {
        id: ServerWorkerId::RemoteAgentMailbox,
        name: "remote_agent_mailbox_loop",
        kind: WorkerKind::TokioTask,
        target: "adk_runtime::services::remote_agent_mailbox::run",
        responsibility: "Serve home-node loopback replies, register requests and settle abandoned handoffs",
        owner: "server::worker_registry",
        start_stage: WorkerStartStage::AfterBootReconcile,
        start_order: 41,
        restart_policy: WorkerRestartPolicy::LoopOwned,
        shutdown_policy: WorkerShutdownPolicy::RuntimeShutdown,
        execution_scope: WorkerExecutionScope::WorkerLocal,
        health_owner: "remote_agent_requests and tracing logs",
        notes: "Disabled without a mailbox configuration or existing requests",
    },
    WorkerSpec {
        id: ServerWorkerId::DelegationResultCards,
        name: "delegation_result_card_loop",
        kind: WorkerKind::TokioTask,
        target: "services::agents::delegation::result_card_loop_with_wakeup",
        responsibility: "Stage one message_outbox result card in the requesting channel for each ended delegation",
        owner: "server::worker_registry",
        start_stage: WorkerStartStage::AfterBootReconcile,
        start_order: 42,
        restart_policy: WorkerRestartPolicy::LoopOwned,
        shutdown_policy: WorkerShutdownPolicy::RuntimeShutdown,
        execution_scope: WorkerExecutionScope::LeaderOnly,
        health_owner: "message_outbox rows keyed delegation-result:<origin> and tracing logs",
        notes: "Reads committed receipts on startup, PostgreSQL notification and reconnect, with a 60-second fallback",
    },
    WorkerSpec {
        id: ServerWorkerId::RoutineRuntime,
        name: "routine-runtime",
        kind: WorkerKind::TokioTask,
        target: "routine_upkeep_loop",
        responsibility: "Seed and maintain scheduled routine state",
        owner: "server::worker_registry",
        start_stage: WorkerStartStage::AfterBootReconcile,
        start_order: 55,
        restart_policy: WorkerRestartPolicy::SkipWhenDisabled,
        shutdown_policy: WorkerShutdownPolicy::RuntimeShutdown,
        execution_scope: WorkerExecutionScope::LeaderOnly,
        health_owner: "routine_runs row state and tracing logs",
        notes: "Skipped when routines.enabled=false or postgres pool unavailable; \
                performs boot recovery of stale running runs before the tick loop starts",
    },
    WorkerSpec {
        id: ServerWorkerId::RoutineExecution,
        name: "routine-execution",
        kind: WorkerKind::TokioTask,
        target: "routine_execution_loop",
        responsibility: "Run scheduled routines assigned to this execution node",
        owner: "server::worker_registry",
        start_stage: WorkerStartStage::AfterBootReconcile,
        start_order: 56,
        restart_policy: WorkerRestartPolicy::SkipWhenDisabled,
        shutdown_policy: WorkerShutdownPolicy::RuntimeShutdown,
        execution_scope: WorkerExecutionScope::WorkerLocal,
        health_owner: "routine_runs row state and tracing logs",
        notes: "Skipped when routines.enabled=false or postgres pool unavailable",
    },
    WorkerSpec {
        id: ServerWorkerId::ProjectPlanner,
        name: "project-planner",
        kind: WorkerKind::TokioTask,
        target: "services::project_engine::planner::planner_loop",
        responsibility: "Reserve ready project stages, start agent turns, post decisions and settle ended ones",
        owner: "server::worker_registry",
        start_stage: WorkerStartStage::AfterBootReconcile,
        start_order: 57,
        restart_policy: WorkerRestartPolicy::LoopOwned,
        shutdown_policy: WorkerShutdownPolicy::RuntimeShutdown,
        execution_scope: WorkerExecutionScope::LeaderOnly,
        health_owner: "stage_runs row state and tracing logs",
        notes: "Runs on startup, PostgreSQL notification and the next due time, with a 60-second fallback",
    },
    WorkerSpec {
        id: ServerWorkerId::ProjectRunner,
        name: "project-runner",
        kind: WorkerKind::TokioTask,
        target: "services::project_engine::planner::runner_loop",
        responsibility: "Consume reserved project runs on this node and call their registered tools and lanes",
        owner: "server::worker_registry",
        start_stage: WorkerStartStage::AfterBootReconcile,
        start_order: 58,
        restart_policy: WorkerRestartPolicy::LoopOwned,
        shutdown_policy: WorkerShutdownPolicy::RuntimeShutdown,
        execution_scope: WorkerExecutionScope::WorkerLocal,
        health_owner: "stage_runs row state and tracing logs",
        notes: "Runs on startup, PostgreSQL notification and the next due time, with a 60-second fallback",
    },
    WorkerSpec {
        id: ServerWorkerId::SessionDiscovery,
        name: "session_discovery_loop",
        kind: WorkerKind::TokioTask,
        target: "services::cluster::session_discovery::run_discovery_loop",
        responsibility: "Enumerate tmux sessions, match to channel bindings, maintain SessionRegistry",
        owner: "server::worker_registry",
        start_stage: WorkerStartStage::AfterBootReconcile,
        start_order: 65,
        restart_policy: WorkerRestartPolicy::RestartableWithBudget(
            DEFAULT_WORKER_LOCAL_RESTART_BUDGET,
        ),
        shutdown_policy: WorkerShutdownPolicy::RuntimeShutdown,
        execution_scope: WorkerExecutionScope::WorkerLocal,
        health_owner: "SessionRegistry contents",
        notes: "Worker-local because tmux is host-scoped — every node must enumerate its own \
                sessions for the cluster registry. Reconcile is instance_id-scoped so peers \
                cannot stomp each other's entries. Boot reconcile runs immediately; subsequent \
                polls every 10s. Unexpected return/panic is restarted with a bounded local \
                budget and capped exponential backoff.",
    },
    WorkerSpec {
        id: ServerWorkerId::WatcherSupervisor,
        name: "watcher_supervisor_loop",
        kind: WorkerKind::TokioTask,
        target: "services::discord::run_session_bound_discord_relay_supervisor",
        responsibility: "Spawn/teardown session-bound StreamRelay tasks in response to SessionRegistry events",
        owner: "server::worker_registry",
        start_stage: WorkerStartStage::AfterBootReconcile,
        start_order: 67,
        restart_policy: WorkerRestartPolicy::LoopOwned,
        shutdown_policy: WorkerShutdownPolicy::RuntimeShutdown,
        execution_scope: WorkerExecutionScope::WorkerLocal,
        health_owner: "watcher-supervisor tracing + per-relay metrics",
        notes: "Epic #2285 / E3 (#2345), wired through E4 (#2411) and E5 (#2412). Always \
                started on Unix hosts. Worker-local because tmux is host-scoped — relays live next to the sessions \
                they observe. Production wires a Discord RelaySink that parses provider JSONL \
                frames and owns Discord terminal delivery for eligible session-bound inflight \
                shapes (rebind-origin/adopted sessions and watcher-owned relays). The legacy \
                watcher remains a fallback for bridge-owned/no-inflight envelopes and for \
                runtimes without a HealthRegistry. LoopOwned terminal semantics: unexpected \
                return/panic is recorded as a worker-local terminal supervision signal; registry \
                does not auto-restart.",
    },
    WorkerSpec {
        id: ServerWorkerId::LocalMaintenance,
        name: "local_maintenance_scheduler_loop",
        kind: WorkerKind::TokioTask,
        target: "maintenance::scheduler_loop",
        responsibility: "Run the worker-local maintenance jobs that clean this node's own files",
        owner: "server::worker_registry",
        start_stage: WorkerStartStage::AfterBootReconcile,
        start_order: 68,
        restart_policy: WorkerRestartPolicy::LoopOwned,
        shutdown_policy: WorkerShutdownPolicy::RuntimeShutdown,
        execution_scope: WorkerExecutionScope::WorkerLocal,
        health_owner: "kv_meta maintenance_job:<job>:<host>:* keys and tracing logs",
        notes: "Runs on each cluster node; run records are keyed by host so nodes never defer each other",
    },
    WorkerSpec {
        id: ServerWorkerId::WsBatchFlusher,
        name: "spawn_batch_flusher",
        kind: WorkerKind::SpawnHelper,
        target: "ws::spawn_batch_flusher",
        responsibility: "Flush deduplicated websocket events into the shared broadcast channel",
        owner: "server::worker_registry",
        start_stage: WorkerStartStage::AfterWebsocketBroadcast,
        start_order: 70,
        restart_policy: WorkerRestartPolicy::LoopOwned,
        shutdown_policy: WorkerShutdownPolicy::RuntimeShutdown,
        execution_scope: WorkerExecutionScope::WorkerLocal,
        health_owner: "websocket broadcast throughput and tracing logs",
        notes: "Starts after the broadcast sender exists because it owns the shared batch buffer",
    },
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
        use crate::db::turns::{
            TerminalOutcome, TurnReceipt, carry_turn_origins, record_turn_receipt,
        };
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
            outcome: TerminalOutcome::Completed,
            confirmed_at: chrono::Utc::now(),
        };
        carry_turn_origins(&pool, &receipt).await.unwrap();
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

    /// A leftover retired `cluster.session_bound_relay_enabled` key loads, and the
    /// session-bound relay supervisor still starts whatever its value.
    #[cfg(unix)]
    #[tokio::test]
    async fn watcher_supervisor_starts_despite_retired_session_bound_relay_key() {
        for value in ["false", "true"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("agentdesk.yaml");
            crate::config::save_to_path(&path, &crate::config::Config::default()).unwrap();
            let mut yaml = std::fs::read_to_string(&path).unwrap();
            assert!(!yaml.contains("\ncluster:"), "default config omits cluster");
            yaml.push_str(&format!(
                "\ncluster:\n  session_bound_relay_enabled: {value}\n"
            ));
            std::fs::write(&path, yaml).unwrap();
            let mut config = crate::config::load_from_path(&path)
                .expect("retired session-bound relay key must not fail config load");
            assert_eq!(config.cluster, crate::config::ClusterConfig::default());
            config.data.dir = dir.path().join("data");
            let mut registry = SupervisedWorkerRegistry::new(
                config,
                None,
                None,
                ClusterRuntime::for_test_with_leader(Arc::new(AtomicBool::new(false))),
            );
            // The spawned task never runs: nothing here yields to the runtime.
            registry.shutdown.store(true, Ordering::Release);
            let spec = WORKER_SPECS
                .into_iter()
                .find(|s| s.id == super::ServerWorkerId::WatcherSupervisor)
                .unwrap();
            assert!(registry.start_worker(spec, None).unwrap().is_none());
            assert_eq!(
                registry
                    .running
                    .iter()
                    .map(|worker| worker.spec.id)
                    .collect::<Vec<_>>(),
                [super::ServerWorkerId::WatcherSupervisor],
                "{value}: the supervisor must be registered"
            );
        }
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
}
