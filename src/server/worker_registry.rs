use anyhow::{Result, anyhow};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::config::Config;
use crate::services::chat::status::HealthRegistry;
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

pub(crate) fn project_agent_ports() -> crate::services::project_engine::AgentPorts {
    use crate::services::chat::{local_api, org_schema::channel_launch_profiles};
    crate::services::project_engine::AgentPorts {
        end_turn: |channel| Box::pin(local_api::end_channel_turn(channel)),
        close_session: |key, reason| Box::pin(local_api::close_session(key, reason)),
        channel_profiles: channel_launch_profiles,
        latest_record: |provider, session| {
            use adk_runtime::services::tui_prompt_dedupe::runtime_binding_for_tmux_session;
            use adk_runtime::services::tui_turn_state::latest_provider_record_unix_nanos;
            let provider = crate::domain::provider::ProviderKind::from_str(provider)?;
            let binding = runtime_binding_for_tmux_session(session)?;
            [&*binding.output_path, binding.relay_output_path()]
                .into_iter()
                .filter_map(|path| {
                    latest_provider_record_unix_nanos(&provider, std::path::Path::new(path))
                })
                .max()
        },
    }
}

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
        "Update the requesting channel card and deliver completed delegation results";
        "Delegation progress and confirmed requester turns";
        "Reads committed receipts on startup, PostgreSQL notification and reconnect, with a 60-second fallback";
        execution_scope: WorkerExecutionScope::WorkerLocal,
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
        "Consume reserved project runs on this node and call their registered tools";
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

struct RunningWorker {
    spec: WorkerSpec,
    _handle: WorkerHandle,
}

pub(crate) struct SupervisedWorkerRegistry {
    config: Config,
    health_registry: Option<Arc<HealthRegistry>>,
    pg_pool: Option<Arc<PgPool>>,
    cluster_runtime: ClusterRuntime,
    pub(super) transcript_context: TranscriptContext,
    shutdown: Arc<AtomicBool>,
    running: Vec<RunningWorker>,
}

impl Drop for SupervisedWorkerRegistry {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
    }
}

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
    async fn remote_delegation_edits_one_card_and_flushes_the_last_state_pg() {
        use crate::db::agents::insert_agent_channels_for_tests as seed_agent;
        use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
        use crate::services::agents::delegation::{
            DelegationOrigin, DelegationTerms, RequestStage, RequesterWake, RequesterWaker,
            WakeOutcome, handoff_origin, keep_accept_card, observe_request_stage, progress,
            record_target, recorded_request, request_stage_label, result_card_loop_with_wakeup,
        };
        use crate::services::chat::pg_wakeup::{FALLBACK, Topic, subscribe};
        use crate::test_support::wait::{WAIT_CAP, await_within};
        use serde_json::{Value, json};
        struct Transport(tokio::sync::mpsc::UnboundedSender<(u64, u64, Value)>);
        #[async_trait::async_trait]
        impl RequesterWaker for Transport {
            async fn edit(
                &self,
                o: &DelegationOrigin,
                worker: u64,
                data: &Value,
            ) -> Result<(), String> {
                self.0
                    .send((o.requester_channel, worker, data.clone()))
                    .unwrap();
                Ok(())
            }
            async fn wake(
                &self,
                _: &sqlx::PgPool,
                _: RequesterWake,
            ) -> Result<WakeOutcome, String> {
                panic!("silent delegation")
            }
        }
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let other = db.connect_and_migrate().await;
        seed_agent(&pool, "requester", Some("7000002"), None).await;
        let mut request = handoff_origin(
            &pool,
            "requester",
            "worker-a",
            true,
            Some("remote"),
            None,
            None,
        )
        .await
        .unwrap();
        let terms =
            DelegationTerms::from_request(true, "requester", Some(false), None, None).unwrap();
        record_target(
            &pool,
            request.metadata.as_ref(),
            7340901,
            &terms,
            request.route.as_mut(),
        )
        .await
        .unwrap();
        request.route.unwrap().commit().await.unwrap();
        let origin = request.delegation.unwrap().origin;
        let inputs = crate::services::agents::input_result::metadata_receipt_origins(
            request.metadata.as_ref(),
        )
        .collect::<Vec<_>>();
        let mut wakeup = subscribe(&pool, Topic::DelegationResult);
        await_within(wakeup.changed(), WAIT_CAP).await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(u64, u64, Value)>();
        let cards = async {
            progress(&other, &inputs, 7340901, "ignored\none\ntwo", false, None).await;
            progress(&other, &inputs, 7340902, "unrelated", false, None).await;
            keep_accept_card(&pool, &origin, json!({"id":"127"}))
                .await
                .unwrap();
            let (channel, worker, first) = await_within(rx.recv(), WAIT_CAP).await.unwrap();
            assert_eq!((channel, worker), (7000002, 7340901));
            assert_eq!(first["preview"], "one\ntwo");
            for stage in [RequestStage::Received, RequestStage::Read] {
                observe_request_stage(&other, &inputs, 7340901, stage).await;
                let recorded = recorded_request(&pool, &origin, 7340901).await.unwrap();
                assert_eq!(request_stage_label(&recorded), stage.label());
                let (_, _, edited) = tokio::time::timeout(Duration::from_secs(4), rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(request_stage_label(&edited), stage.label());
                assert_eq!(edited["card"]["id"], first["card"]["id"]);
            }
            let before = tokio::time::Instant::now();
            progress(&other, &inputs, 7340901, "next", false, None).await;
            let (_, _, preview) = tokio::time::timeout(Duration::from_secs(20), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(before.elapsed() >= Duration::from_secs(10));
            assert_eq!(preview["preview"], "next");
            assert_eq!(preview["card"]["id"], first["card"]["id"]);
            crate::services::agents::delegation::user_stop::stop(&other, &origin.id(), 1)
                .await
                .unwrap()
                .unwrap();
            let (_, _, stopped) = tokio::time::timeout(Duration::from_secs(4), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(stopped["user_stopped_at"].is_string());
            assert_eq!(stopped["card"]["id"], first["card"]["id"]);
            let receipt = TurnReceipt {
                turn_id: "discord:7340901:1",
                channel_id: "7340901",
                agent_id: Some("worker-a"),
                provider: "antigravity",
                session_key: None,
                started_at: None,
                consumed_origin_ids: &inputs,
                outcome: TerminalOutcome::Cancelled,
                confirmed_at: chrono::Utc::now(),
            };
            record_turn_receipt(&other, &receipt).await.unwrap();
            let (_, _, last) = tokio::time::timeout(Duration::from_secs(4), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(last["phase"], "cancelled");
            assert_eq!(last["card"]["id"], first["card"]["id"]);
        };
        tokio::select! {
            () = result_card_loop_with_wakeup(pool.clone(),Some(Arc::new(Transport(tx))),wakeup.into_stream(),FALLBACK) => panic!("publisher exited"),
            () = cards => {}
        }
        other.close().await;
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
        use crate::services::chat::session_termination::route_tests;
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
                human_author: false,
                discord_message_id: 1_500_000_000_000_000_001,
                origin_guild_id: 10,
                origin_channel_id: 20,
                reply_bot_identity: 30,
                display_name: None,
                service: "pilot",
                grok_agent: None,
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
        use crate::db::projects::{create, items, runs};
        use crate::domain::pipeline::{ProjectInput, ProjectStatus};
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
        let pipeline = crate::db::projects::pipelines::Expanded::plain(pipeline);
        create(&pool, &project, &pipeline, "tester", &Default::default())
            .await
            .unwrap();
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

    fn leader_only_spec_for_test() -> super::WorkerSpec {
        WORKER_SPECS
            .iter()
            .copied()
            .find(|spec| spec.execution_scope == WorkerExecutionScope::LeaderOnly)
            .expect("at least one leader-only worker spec is registered")
    }

    #[tokio::test(start_paused = true)]
    async fn supervisor_respawns_worker_after_lease_takeover() {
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
                    std::future::pending::<()>().await;
                }
            },
        ));

        tokio::time::advance(Duration::from_secs(3)).await;
        tokio::task::yield_now().await;
        assert_eq!(spawn_count.load(Ordering::Acquire), 0);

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

        leader_active.store(true, Ordering::Release);
        tokio::time::advance(Duration::from_secs(8)).await;
        tokio::task::yield_now().await;
        assert_eq!(
            spawn_count.load(Ordering::Acquire),
            2,
            "worker must re-spawn after lease takeover (regression guard for #2202)"
        );
        assert_eq!(LEADER_ONLY_WORKER_ACTIVE_COUNT.load(Ordering::Acquire), 1);

        shutdown.store(true, Ordering::Release);
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::task::yield_now().await;
        let _ = tokio::time::timeout(Duration::from_secs(2), supervisor).await;
    }
}
