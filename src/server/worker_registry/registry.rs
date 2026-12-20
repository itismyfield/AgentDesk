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
            transcript_cleanup::MAX_AGE,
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

    pub(crate) async fn run_boot_only_steps(&self) -> Result<()> {
        for step in BOOT_ONLY_STEPS {
            tracing::info!(
                boot_step = step.name,
                order = step.order,
                responsibility = step.responsibility,
                "running boot-only server step"
            );
            match step.id {
                BootStepId::RefreshMemoryHealth => {
                    super::super::refresh_memory_health_for_startup().await;
                }
            }
        }
        Ok(())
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
                    return Ok(None);
                }
                let Some(sync_pg_pool) = self.pg_pool.clone() else {
                    self.log_skip(spec, "postgres pool unavailable");
                    return Ok(None);
                };
                self.register_leader_tokio(spec, move || {
                    let sync_pg_pool = sync_pg_pool.clone();
                    async move {
                        super::super::github_sync::github_sync_loop(sync_pg_pool, sync_interval)
                            .await;
                    }
                });
                Ok(None)
            }
            ServerWorkerId::PolicyTick => {
                let Some(tick_pg_pool) = self.pg_pool.clone() else {
                    self.log_skip(spec, "postgres pool unavailable");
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
                            let work = super::super::policy_tick::policy_tick_loop(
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
                Ok(None)
            }
            ServerWorkerId::RateLimitSync => {
                let Some(rate_limit_pg_pool) = self.pg_pool.clone() else {
                    self.log_skip(spec, "postgres pool unavailable");
                    return Ok(None);
                };
                self.register_leader_tokio(spec, move || {
                    let rate_limit_pg_pool = rate_limit_pg_pool.clone();
                    async move {
                        super::super::rate_limit_sync::rate_limit_sync_loop(rate_limit_pg_pool)
                            .await;
                    }
                });
                Ok(None)
            }
            ServerWorkerId::MaintenanceScheduler | ServerWorkerId::LocalMaintenance => {
                let Some(maintenance_pg_pool) = self.pg_pool.clone() else {
                    self.log_skip(spec, "postgres pool unavailable");
                    return Ok(None);
                };
                let prompt_manifest_retention = self.config.prompt_manifest_retention.clone();
                #[cfg(unix)]
                let (shutdown, transcript_context) =
                    (self.shutdown.clone(), self.transcript_context);
                let run = move || {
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
                };
                match spec.execution_scope {
                    WorkerExecutionScope::LeaderOnly => self.register_leader_tokio(spec, run),
                    WorkerExecutionScope::WorkerLocal => self.register_tokio(spec, run),
                }
                Ok(None)
            }
            ServerWorkerId::MessageOutbox => {
                let Some(outbox_pg_pool) = self.pg_pool.clone() else {
                    self.log_skip(spec, "postgres pool unavailable");
                    return Ok(None);
                };
                let outbox_health_registry = self.health_registry.clone();
                self.register_leader_tokio(spec, move || {
                    let outbox_pg_pool = outbox_pg_pool.clone();
                    let outbox_health_registry = outbox_health_registry.clone();
                    async move {
                        super::super::message_outbox_loop(outbox_pg_pool, outbox_health_registry)
                            .await;
                    }
                });
                Ok(None)
            }
            ServerWorkerId::RemoteAgentMailbox => {
                let Some(pool) = self
                    .pg_pool
                    .clone()
                    .filter(|_| crate::config::remote_agents::has_work())
                else {
                    self.log_skip(spec, "remote mailbox disabled");
                    return Ok(None);
                };
                self.register_tokio(spec, move || {
                    adk_runtime::services::remote_agent_mailbox::run(pool.clone())
                });
                Ok(None)
            }
            ServerWorkerId::DelegationResultCards => {
                let Some(pool) = self.pg_pool.clone() else {
                    self.log_skip(spec, "postgres pool unavailable");
                    return Ok(None);
                };
                self.register_leader_tokio(spec, move || {
                    use crate::services::discord::pg_wakeup::{self, Topic};

                    let wakeups =
                        pg_wakeup::subscribe(&pool, Topic::DelegationResult).into_stream();
                    crate::services::agents::delegation::result_card_loop_with_wakeup(
                        pool.as_ref().clone(),
                        wakeups,
                        pg_wakeup::FALLBACK,
                    )
                });
                Ok(None)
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
                Ok(Some(buffer))
            }
            ServerWorkerId::SessionDiscovery => {
                if !cfg!(unix) {
                    self.log_skip(spec, "tmux session discovery requires Unix; native process sessions use their owned registry");
                    return Ok(None);
                }
                let Some(discovery_pg_pool) = self.pg_pool.clone() else {
                    self.log_skip(spec, "postgres pool unavailable");
                    return Ok(None);
                };
                let instance_id = Some(self.cluster_runtime.instance_id().to_string());
                let shutdown = self.shutdown.clone();
                // Worker-local (not register_leader_tokio): tmux is host-scoped,
                // so every node must enumerate its own sessions. The registry's
                // reconcile_for_node is instance_id-scoped to keep peers from
                // stomping each other's entries.
                self.register_tokio(spec, move || {
                    let instance_id = instance_id.clone();
                    let discovery_pg_pool = discovery_pg_pool.clone();
                    let shutdown = shutdown.clone();
                    async move {
                        crate::services::cluster::session_discovery::run_discovery_loop(
                            instance_id,
                            discovery_pg_pool,
                            crate::services::cluster::session_discovery::DiscoveryConfig::default(),
                            shutdown,
                        )
                        .await;
                    }
                });
                Ok(None)
            }
            ServerWorkerId::WatcherSupervisor => {
                #[cfg(not(unix))]
                {
                    self.log_skip(spec, "session-bound relay supervisor requires Unix tmux");
                    return Ok(None);
                }

                #[cfg(unix)]
                {
                    let shutdown = self.shutdown.clone();
                    // Worker-local: tmux is host-scoped, so every node supervises
                    // its own relays. No leader gating — peer hosts can't observe
                    // each other's sessions anyway.
                    let health_registry = self.health_registry.clone();
                    self.register_tokio(spec, move || {
                        let health_registry = health_registry.clone();
                        let shutdown = shutdown.clone();
                        async move {
                            crate::services::discord::run_session_bound_discord_relay_supervisor(
                                health_registry,
                                shutdown,
                            )
                            .await;
                        }
                    });
                    Ok(None)
                }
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
                let Some(routine_pg_pool) = self.pg_pool.clone() else {
                    self.log_skip(
                        spec,
                        "postgres pool unavailable; routines require postgresql",
                    );
                    return Ok(None);
                };
                let routines_config = self.config.routines.clone();
                let routine_health_registry = self.health_registry.clone();
                let cluster = self.cluster_runtime.clone();
                use super::super::routine_runtime::{routine_execution_loop, routine_upkeep_loop};
                if spec.id == ServerWorkerId::RoutineRuntime {
                    self.register_leader_tokio(spec, move || {
                        routine_upkeep_loop(
                            routine_pg_pool.clone(),
                            routine_health_registry.clone(),
                            routines_config.clone(),
                            tick_secs,
                        )
                    });
                } else {
                    self.register_tokio(spec, move || {
                        routine_execution_loop(
                            routine_pg_pool.clone(),
                            routine_health_registry.clone(),
                            routines_config.clone(),
                            tick_secs,
                            cluster.clone(),
                        )
                    });
                }
                Ok(None)
            }
        }
    }

    pub(super) fn register_tokio<MakeFuture, Fut>(
        &mut self,
        spec: WorkerSpec,
        make_future: MakeFuture,
    ) where
        MakeFuture: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let future = super::super::worker_recovery::supervise_worker_local(
            spec,
            self.shutdown.clone(),
            make_future,
            move |reason, expected_shutdown, auto_restart, restart_attempt| {
                record_worker_local_terminal_signal(
                    spec,
                    reason,
                    expected_shutdown,
                    auto_restart,
                    restart_attempt,
                );
            },
            // #4515 PR3: restart-budget exhaustion completes the recovery circuit
            // — readiness down (via the Exhausted recovery state) plus process
            // exit so launchd KeepAlive restarts a clean process.
            super::super::worker_recovery::production_fatal_hook(self.shutdown.clone()),
        );
        self.running.push(RunningWorker {
            spec,
            _handle: WorkerHandle::Tokio {
                _handle: tokio::spawn(future),
            },
        });
    }

    pub(super) fn register_leader_tokio<MakeFuture, Fut>(
        &mut self,
        spec: WorkerSpec,
        make_future: MakeFuture,
    ) where
        MakeFuture: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let future = Self::supervise_leader_tokio_worker(
            spec,
            self.cluster_runtime.clone(),
            self.shutdown.clone(),
            make_future,
        );
        self.running.push(RunningWorker {
            spec,
            _handle: WorkerHandle::Tokio {
                _handle: tokio::spawn(future),
            },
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
                    tracing::warn!(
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
                        "leader-only worker future exited"
                    );
                }
                _ = cluster_runtime.wait_until_leader_epoch_ends(epoch) => {
                    tracing::warn!(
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
                        instance_id = cluster_runtime.instance_id(),
                        "leader-only worker self-fenced after cluster leadership was lost"
                    );
                }
                _ = wait_until_shutdown(shutdown.clone()) => {
                    tracing::info!(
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
        tracing::info!(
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
            "starting supervised worker"
        );
    }

    pub(super) fn log_skip(&self, spec: WorkerSpec, reason: &str) {
        tracing::info!(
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
            reason,
            "skipping supervised worker"
        );
    }
}
