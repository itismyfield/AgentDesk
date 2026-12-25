//! Worker construction, startup staging, and supervision loops.

use super::*;

#[cfg(unix)]
mod transcript_cleanup;

#[cfg(unix)]
async fn protected_transcript_ids(
    pool: std::sync::Arc<PgPool>,
    wait: Duration,
) -> Option<std::collections::HashSet<uuid::Uuid>> {
    let ids = tokio::time::timeout(
        wait,
        crate::db::dispatched_sessions::load_transcript_retained_session_ids_pg(
            &pool,
            transcript_cleanup::MAX_IDLE,
        ),
    )
    .await
    .ok()
    .and_then(Result::ok)?;
    Some(
        ids.into_iter()
            .filter_map(|id| uuid::Uuid::parse_str(id.trim()).ok())
            .collect(),
    )
}

async fn poll_leader_epoch<F: Future>(
    runtime: &ClusterRuntime,
    epoch: u64,
    future: F,
) -> F::Output {
    tokio::pin!(future);
    std::future::poll_fn(|cx| {
        if runtime.leader_epoch() == Some(epoch) {
            future.as_mut().poll(cx)
        } else {
            std::task::Poll::Pending
        }
    })
    .await
}

impl SupervisedWorkerRegistry {
    pub(crate) fn new(
        config: Config,
        health_registry: Option<Arc<HealthRegistry>>,
        pg_pool: Option<Arc<PgPool>>,
        cluster_runtime: ClusterRuntime,
    ) -> Self {
        Self {
            config,
            health_registry,
            pg_pool,
            cluster_runtime,
            #[cfg(unix)]
            transcript_context: || None,
            shutdown: Arc::new(AtomicBool::new(false)),
            running: Vec::new(),
        }
    }

    pub(crate) fn start_after_boot_reconcile(&mut self) -> Result<()> {
        self.start_stage(WorkerStartStage::AfterBootReconcile, None)
            .map(|_| ())
    }

    pub(crate) fn start_after_websocket_broadcast(
        &mut self,
        broadcast_tx: BroadcastTx,
    ) -> Result<BatchBuffer> {
        self.start_stage(
            WorkerStartStage::AfterWebsocketBroadcast,
            Some(broadcast_tx),
        )?
        .ok_or_else(|| anyhow!("missing websocket batch flusher registration"))
    }

    pub(super) fn start_stage(
        &mut self,
        stage: WorkerStartStage,
        broadcast_tx: Option<BroadcastTx>,
    ) -> Result<Option<BatchBuffer>> {
        let mut batch_buffer = None;
        for spec in WORKER_SPECS {
            if spec.start_stage != stage || self.is_started(spec.id) {
                continue;
            }
            self.log_start(spec);
            batch_buffer = self
                .start_worker(spec, broadcast_tx.clone())?
                .or(batch_buffer);
        }
        tracing::info!(
            stage = stage.as_doc_str(),
            started = self
                .running
                .iter()
                .filter(|worker| worker.spec.start_stage == stage)
                .count(),
            "supervised worker stage complete"
        );
        Ok(batch_buffer)
    }

    fn require_pg_pool(&self, spec: WorkerSpec, reason: &str) -> Option<Arc<PgPool>> {
        let pool = self.pg_pool.clone();
        if pool.is_none() {
            self.log_skip(spec, reason);
        }
        pool
    }

    pub(super) fn start_worker(
        &mut self,
        spec: WorkerSpec,
        broadcast_tx: Option<BroadcastTx>,
    ) -> Result<Option<BatchBuffer>> {
        if spec.execution_scope == WorkerExecutionScope::LeaderOnly
            && !self.config.cluster.runtime_profile.modules().hub_services
        {
            self.log_skip(spec, "disabled by runner runtime profile");
            return Ok(None);
        }
        match spec.id {
            ServerWorkerId::GithubSync => {
                let sync_interval = self.config.github.sync_interval_minutes;
                if sync_interval == 0 {
                    self.log_skip(spec, "github.sync_interval_minutes <= 0");
                } else if let Some(pool) = self.require_pg_pool(spec, "postgres pool unavailable") {
                    self.register_tokio(spec, move || {
                        super::super::github_sync::github_sync_loop(pool.clone(), sync_interval)
                    });
                }
            }
            ServerWorkerId::PolicyTick => {
                let Some(tick_pg_pool) = self.require_pg_pool(spec, "postgres pool unavailable")
                else {
                    return Ok(None);
                };
                let tick_config = Arc::new(self.config.clone());
                let tick_cluster_runtime = self.cluster_runtime.clone();
                let shutdown = self.shutdown.clone();
                let tick_health_registry = self.health_registry.clone();
                self.register_thread(spec, "policy-tick", move || {
                    #[cfg(test)]
                    record_policy_tick_captured_registry(
                        tick_health_registry
                            .as_ref()
                            .map(|registry| Arc::as_ptr(registry) as usize),
                    );
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap_or_else(|e| {
                            tracing::warn!("Fatal: failed to create policy-tick runtime: {e}");
                            std::process::exit(1);
                        });
                    loop {
                        if !rt.block_on(wait_until_leader_or_shutdown(
                            &tick_cluster_runtime,
                            shutdown.clone(),
                        )) {
                            break;
                        }
                        let Some(epoch) = tick_cluster_runtime.leader_epoch() else {
                            continue;
                        };
                        let _epoch = LeaderOnlyWorkerEpoch::start(spec);
                        rt.block_on(async {
                            let work = super::super::maintenance_tick::policy_tick_loop(
                                Some(tick_pg_pool.clone()),
                                Some(tick_cluster_runtime.clone()),
                                Some(shutdown.clone()),
                                tick_health_registry.clone(),
                                tick_config.clone(),
                            );
                            tokio::select! {
                                _ = poll_leader_epoch(&tick_cluster_runtime, epoch, work) => {}
                                _ = tick_cluster_runtime.wait_until_leader_epoch_ends(epoch) => {}
                            }
                        });
                        drop(_epoch);
                        if shutdown.load(Ordering::Acquire) {
                            break;
                        }
                        // Build the Sleep future inside `block_on` so the Tokio
                        // reactor handle is in scope. Constructing it outside
                        // panics with "there is no reactor running".
                        rt.block_on(async {
                            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                        });
                    }
                })?;
            }
            ServerWorkerId::RateLimitSync => {
                if let Some(pool) = self.require_pg_pool(spec, "postgres pool unavailable") {
                    self.register_tokio(spec, move || {
                        super::super::rate_limit_sync::rate_limit_sync_loop(pool.clone())
                    });
                }
            }
            ServerWorkerId::MaintenanceScheduler | ServerWorkerId::LocalMaintenance => {
                if let Some(maintenance_pg_pool) =
                    self.require_pg_pool(spec, "postgres pool unavailable")
                {
                    let prompt_manifest_retention = self.config.prompt_manifest_retention.clone();
                    #[cfg(unix)]
                    let (shutdown, transcript_context) =
                        (self.shutdown.clone(), self.transcript_context);
                    self.register_tokio(spec, move || {
                        let maintenance_pool = maintenance_pg_pool.clone();
                        let scheduler = super::super::maintenance::scheduler_loop(
                            maintenance_pool.clone(),
                            prompt_manifest_retention.clone(),
                            spec.execution_scope,
                        );
                        #[cfg(unix)]
                        let shutdown = shutdown.clone();
                        async move {
                            #[cfg(unix)]
                            if spec.execution_scope == WorkerExecutionScope::WorkerLocal {
                                tokio::select! {
                                    () = scheduler => {},
                                    () = transcript_cleanup::run(maintenance_pool, shutdown, transcript_context, protected_transcript_ids, crate::services::process::recorded_group_gone) => {},
                                }
                                return;
                            }
                            scheduler.await;
                        }
                    });
                }
            }
            ServerWorkerId::MessageOutbox => {
                if let Some(pool) = self.require_pg_pool(spec, "postgres pool unavailable") {
                    let health_registry = self.health_registry.clone();
                    self.register_tokio(spec, move || {
                        super::super::message_outbox_loop(pool.clone(), health_registry.clone())
                    });
                }
            }
            ServerWorkerId::RemoteAgentMailbox => {
                use crate::services::discord::pg_wakeup::{FALLBACK, subscribe_intake};
                use adk_runtime::services::remote_agent_mailbox::{WAKE_TARGET, is_home, run};

                if let Some(pool) = self.pg_pool.clone().filter(|_| is_home()) {
                    self.register_tokio(spec, move || {
                        let wakeups = subscribe_intake(&pool, WAKE_TARGET, "").into_stream();
                        run(pool.clone(), wakeups, FALLBACK)
                    });
                } else {
                    self.log_skip(spec, "this node is not the remote mailbox home");
                }
            }
            ServerWorkerId::RemoteAgentMailboxSweep => {
                use crate::services::discord::pg_wakeup::{FALLBACK, subscribe_intake};
                use adk_runtime::services::remote_agent_mailbox::{WAKE_TARGET, sweep};

                if let Some(pool) = self.require_pg_pool(spec, "postgres pool unavailable") {
                    self.register_tokio(spec, move || {
                        let wakeups = subscribe_intake(&pool, WAKE_TARGET, "").into_stream();
                        sweep(pool.clone(), wakeups, FALLBACK)
                    });
                }
            }
            ServerWorkerId::DelegationResultCards => {
                if let Some(pool) = self.require_pg_pool(spec, "postgres pool unavailable") {
                    let waker = self.health_registry.clone();
                    self.register_tokio(spec, move || {
                        use crate::services::discord::pg_wakeup::{self, Topic};

                        let wakeups =
                            pg_wakeup::subscribe(&pool, Topic::DelegationResult).into_stream();
                        crate::services::agents::delegation::result_card_loop_with_wakeup(
                            pool.as_ref().clone(),
                            waker.clone().map(|registry| registry as _),
                            wakeups,
                            pg_wakeup::FALLBACK,
                        )
                    });
                }
            }
            ServerWorkerId::SessionRotation => {
                if let Some(pool) = self.require_pg_pool(spec, "postgres pool unavailable") {
                    let Some(registry) = self.health_registry.clone() else {
                        self.log_skip(spec, "health registry unavailable");
                        return Ok(None);
                    };
                    let node = self.cluster_runtime.instance_id().to_owned();
                    self.register_tokio(spec, move || {
                        crate::server::routes::agents_turn_target::rotation::advance::run(
                            registry.clone(),
                            pool.as_ref().clone(),
                            node.clone(),
                        )
                    });
                }
            }
            ServerWorkerId::Reminders => {
                let Some(config) = crate::services::reminders::worker_config(
                    &self.config,
                    self.cluster_runtime.instance_id(),
                ) else {
                    self.log_skip(spec, "reminders worker not designated or not supported");
                    return Ok(None);
                };
                if let Some(pool) = self.require_pg_pool(spec, "postgres pool unavailable") {
                    let shutdown = self.shutdown.clone();
                    self.register_tokio(spec, move || {
                        crate::services::reminders::run(
                            pool.clone(),
                            config.clone(),
                            shutdown.clone(),
                        )
                    });
                }
            }
            ServerWorkerId::WsBatchFlusher => {
                let tx = broadcast_tx.ok_or_else(|| {
                    anyhow!(
                        "worker {} requires a websocket broadcast sender before startup",
                        spec.name
                    )
                })?;
                let buffer = crate::eventbus::spawn_batch_flusher(tx);
                self.running.push(RunningWorker {
                    spec,
                    _handle: WorkerHandle::SpawnHelper,
                });
                return Ok(Some(buffer));
            }
            ServerWorkerId::RoutineRuntime | ServerWorkerId::RoutineExecution => {
                if !self.config.routines.enabled {
                    self.log_skip(spec, "routines.enabled=false");
                    return Ok(None);
                }
                let tick_secs = match validate_routine_runtime_config(&self.config.routines) {
                    Ok(value) => value,
                    Err(error) => {
                        self.log_skip(spec, error.message());
                        return Ok(None);
                    }
                };
                let Some(pool) = self.require_pg_pool(
                    spec,
                    "postgres pool unavailable; routines require postgresql",
                ) else {
                    return Ok(None);
                };
                let routines_config = self.config.routines.clone();
                let routine_health_registry = self.health_registry.clone();
                let cluster = self.cluster_runtime.clone();
                use super::super::routine_runtime::{routine_execution_loop, routine_upkeep_loop};
                if spec.id == ServerWorkerId::RoutineRuntime {
                    self.register_tokio(spec, move || {
                        routine_upkeep_loop(
                            pool.clone(),
                            routine_health_registry.clone(),
                            routines_config.clone(),
                            tick_secs,
                        )
                    });
                } else {
                    self.register_tokio(spec, move || {
                        routine_execution_loop(
                            pool.clone(),
                            routine_health_registry.clone(),
                            routines_config.clone(),
                            tick_secs,
                            cluster.clone(),
                        )
                    });
                }
            }
            ServerWorkerId::ProjectPlanner | ServerWorkerId::ProjectRunner => {
                use crate::services::discord::{decisions, pg_wakeup};
                use crate::services::project_engine::planner::{planner_loop, runner_loop};
                use crate::services::project_engine::{Engine, tool::Runner};
                use crate::services::routines::discord_port::RoutineBotHttpPort;

                let Some(pool) = self.require_pg_pool(spec, "postgres pool unavailable") else {
                    return Ok(None);
                };
                let pool = (*pool).clone();
                let woken = |pool: &PgPool| {
                    pg_wakeup::subscribe(pool, pg_wakeup::Topic::ProjectEngine).into_stream()
                };
                if spec.id == ServerWorkerId::ProjectPlanner {
                    let registry = self.health_registry.clone();
                    let node = self.cluster_runtime.instance_id().to_owned();
                    self.register_tokio(spec, move || {
                        let asking = pool.clone();
                        let engine = Engine {
                            pool: pool.clone(),
                            node: node.clone(),
                            bots: registry.clone().map(|by| by as Arc<dyn RoutineBotHttpPort>),
                            post: Box::new(move |question| {
                                let pool = asking.clone();
                                Box::pin(
                                    async move { decisions::ask_for_run(&pool, question).await },
                                )
                            }),
                        };
                        planner_loop(engine, woken(&pool), pg_wakeup::FALLBACK)
                    });
                } else {
                    let Some(root) = crate::config::runtime_root() else {
                        self.log_skip(spec, "runtime root unavailable");
                        return Ok(None);
                    };
                    let runner = Arc::new(Runner {
                        pool,
                        node: self.cluster_runtime.instance_id().to_owned(),
                        dir: root.join("project-runs"),
                        api: self.config.server.local_base_url(),
                        cancelled: Default::default(),
                        called: Default::default(),
                        launching: Default::default(),
                    });
                    self.register_tokio(spec, move || {
                        let wakeups = woken(&runner.pool);
                        runner_loop(runner.clone(), wakeups, pg_wakeup::FALLBACK)
                    });
                }
            }
        }
        Ok(None)
    }

    pub(super) fn register_tokio<MakeFuture, Fut>(
        &mut self,
        spec: WorkerSpec,
        make_future: MakeFuture,
    ) where
        MakeFuture: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let handle = match spec.execution_scope {
            WorkerExecutionScope::LeaderOnly => tokio::spawn(Self::supervise_leader_tokio_worker(
                spec,
                self.cluster_runtime.clone(),
                self.shutdown.clone(),
                make_future,
            )),
            WorkerExecutionScope::WorkerLocal => {
                tokio::spawn(super::super::worker_recovery::supervise_worker_local(
                    spec,
                    self.shutdown.clone(),
                    make_future,
                    move |reason, expected_shutdown| {
                        record_worker_local_terminal_signal(spec, reason, expected_shutdown);
                    },
                ))
            }
        };
        self.running.push(RunningWorker {
            spec,
            _handle: WorkerHandle::Tokio { _handle: handle },
        });
    }

    pub(super) async fn supervise_leader_tokio_worker<MakeFuture, Fut>(
        spec: WorkerSpec,
        cluster_runtime: ClusterRuntime,
        shutdown: Arc<AtomicBool>,
        make_future: MakeFuture,
    ) where
        MakeFuture: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        loop {
            if !wait_until_leader_or_shutdown(&cluster_runtime, shutdown.clone()).await {
                break;
            }
            let Some(epoch) = cluster_runtime.leader_epoch() else {
                continue;
            };
            let _epoch = LeaderOnlyWorkerEpoch::start(spec);
            tokio::select! {
                _ = poll_leader_epoch(&cluster_runtime, epoch, async { make_future().await }) => {
                    worker_event!(
                        warn,
                        spec,
                        "leader-only worker future exited"
                    );
                }
                _ = cluster_runtime.wait_until_leader_epoch_ends(epoch) => {
                    worker_event!(
                        warn,
                        spec,
                        instance_id = cluster_runtime.instance_id(),
                        "leader-only worker self-fenced after cluster leadership was lost"
                    );
                }
                _ = wait_until_shutdown(shutdown.clone()) => {
                    worker_event!(
                        info,
                        spec,
                        "leader-only worker supervisor shutting down"
                    );
                    break;
                }
            }
            drop(_epoch);
            if shutdown.load(Ordering::Acquire) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    }

    pub(super) fn register_thread<F>(&mut self, spec: WorkerSpec, name: &str, body: F) -> Result<()>
    where
        F: FnOnce() + Send + 'static,
    {
        let handle = std::thread::Builder::new()
            .name(name.to_string())
            .spawn(body)
            .map_err(|e| anyhow!("Failed to spawn {} thread: {e}", spec.name))?;
        self.running.push(RunningWorker {
            spec,
            _handle: WorkerHandle::Thread { _handle: handle },
        });
        Ok(())
    }

    pub(super) fn is_started(&self, id: ServerWorkerId) -> bool {
        self.running.iter().any(|worker| worker.spec.id == id)
    }

    pub(super) fn log_start(&self, spec: WorkerSpec) {
        worker_event!(info, spec, "starting supervised worker");
    }

    pub(super) fn log_skip(&self, spec: WorkerSpec, reason: &str) {
        worker_event!(info, spec, reason, "skipping supervised worker");
    }
}
