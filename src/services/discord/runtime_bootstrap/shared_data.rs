use super::*;
use crate::services::discord::shared_state::RuntimePorts;

pub(in crate::services::discord) const RUNTIME_PORTS: RuntimePorts = RuntimePorts {
    catch_up_retry_sweep: crate::services::discord::catch_up::catch_up_missed_messages_for_retry,
    #[cfg(unix)]
    consent_endpoint: crate::services::discord::recovery_engine::consent_endpoint::endpoint,
};

pub(super) struct RuntimeServices {
    pub(super) initial_skills: Vec<(String, String)>,
    pub(super) token_hash: String,
    pub(super) api_port: u16,
    pub(super) health_registry: Arc<health::HealthRegistry>,
    pub(super) pg_pool: Option<sqlx::PgPool>,
}

pub(super) struct ProcessLifecycleCounters {
    pub(super) global_active: Arc<std::sync::atomic::AtomicUsize>,
    pub(super) global_finalizing: Arc<std::sync::atomic::AtomicUsize>,
    pub(super) shutdown_remaining: Arc<std::sync::atomic::AtomicUsize>,
}

pub(super) struct RestoredSessionState<'a> {
    pub(super) model_overrides: &'a [(ChannelId, String)],
    pub(super) fast_mode_channels: &'a [ChannelId],
}

pub(super) fn run_bot_build_shared_data(
    bot_settings: DiscordBotSettings,
    provider: &ProviderKind,
    services: RuntimeServices,
    counters: ProcessLifecycleCounters,
    restored: RestoredSessionState<'_>,
) -> Arc<SharedData> {
    let RuntimeServices {
        initial_skills,
        token_hash,
        api_port,
        health_registry,
        pg_pool,
    } = services;
    crate::services::discord::health::runtime_registry::publish_runtime_registry(&health_registry);
    let ProcessLifecycleCounters {
        global_active,
        global_finalizing,
        shutdown_remaining,
    } = counters;
    let RestoredSessionState {
        model_overrides: restored_model_overrides,
        fast_mode_channels: restored_fast_mode_channels,
    } = restored;
    let (fast_mode_session_reset_pending, session_reset_pending) =
        restored_fast_mode_resets(&bot_settings);
    let process_generation = runtime_store::allocate_process_generation();
    let tmux_relay_coords = Arc::new(dashmap::DashMap::new());
    let mut prepared_bot_state = None;
    let engine_runtime =
        EngineRuntime::new(provider.clone(), api_port, pg_pool, initial_skills, || {
            let core = Mutex::new(CoreState {
                sessions: HashMap::new(),
            });
            let mailboxes = ChannelMailboxRegistry::default();
            let settings = tokio::sync::RwLock::new(bot_settings);
            let api_timestamps = dashmap::DashMap::new();
            prepared_bot_state = Some((settings, api_timestamps));
            (core, mailboxes)
        });
    let (settings, api_timestamps) =
        prepared_bot_state.expect("bootstrap storage initialized once");
    Arc::new(SharedData {
        engine: engine_runtime,
        prior_selector_cwds: Default::default(),
        settings,
        api_timestamps,
        tmux_relay_coords,
        restart: RestartLifecycle {
            timer_woken: Default::default(),
            channel_recovery: Default::default(),
            boot_live_history: Default::default(),
            replay_restart: std::sync::OnceLock::new(),
            #[cfg(unix)]
            native_channel_owners: std::sync::OnceLock::new(),
            recovering_channels: dashmap::DashMap::new(),
            shutting_down: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            input_grants: Default::default(),
            intake_worker_lifecycle:
                crate::services::cluster::intake_worker::IntakeWorkerLifecycle::default(),
            current_generation: process_generation,
            restoring_inputs: Default::default(),
            restart_pending: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            reconcile_done: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            deferred_hook_backlog: std::sync::atomic::AtomicUsize::new(0),
            deferred_hook_channels: dashmap::DashMap::new(),
            queue_transition_waiters: Default::default(),
            setting_commands: Default::default(),
            queue_release_waits: Default::default(),
            recovery_started_at: std::time::Instant::now(),
            recovery_duration_ms: std::sync::atomic::AtomicU64::new(0),
            global_active,
            global_finalizing,
            shutdown_remaining,
            shutdown_counted: std::sync::atomic::AtomicBool::new(false),
            shutdown_slot_consumed: std::sync::atomic::AtomicBool::new(false),
            gateway_waiter_cancellation: std::sync::Mutex::new(None),
            gateway_lease_diagnostics: Default::default(),
            gateway_handback_health: Arc::default(),
        },
        dispatch: DispatchRoutingState::default(),
        bot_connected: std::sync::atomic::AtomicBool::new(false),
        overrides: SessionOverrideState {
            model_overrides: {
                let map = dashmap::DashMap::new();
                restore_model_overrides(&map, restored_model_overrides);
                map
            },
            fast_mode_channels: restored_fast_mode_channels.iter().copied().collect(),
            fast_mode_session_reset_pending,
            model_session_reset_pending: dashmap::DashSet::new(),
            session_reset_pending,
            model_picker_pending: dashmap::DashMap::new(),
        },
        last_message_ids: dashmap::DashMap::new(),
        catch_up_retry_pending: dashmap::DashMap::new(),
        catch_up_scan_in_progress: dashmap::DashMap::new(),
        tenure_gate: Default::default(),
        channel_rosters: dashmap::DashMap::new(),
        http: RuntimeHttpCache {
            cached_serenity_ctx: tokio::sync::OnceCell::new(),
            cached_bot_token: tokio::sync::OnceCell::new(),
        },
        token_hash,
        health_registry: (&health_registry).into(),
        known_slash_commands: tokio::sync::OnceCell::new(),
        recorded_prompt_ends: tokio::sync::broadcast::channel(256).0,
        turn_completion_events: tokio::sync::broadcast::channel(
            crate::services::discord::turn_completion_events::TURN_COMPLETION_EVENT_BUS_CAPACITY,
        )
        .0,
        turn_view_reconciler:
            crate::services::discord::turn_view_reconciler::TurnViewReconciler::default(),
        router_ports: crate::services::discord::router::ROUTER_PORTS,
        runtime_ports: RUNTIME_PORTS,
    })
}

#[cfg(test)]
pub(in crate::services::discord) mod test_fixture {
    use crate::services::discord::SharedData;
    use crate::services::discord::router::ROUTER_PORTS;
    use crate::services::discord::shared_data::make_shared_data_for_tests_with_ports;
    use std::sync::{Arc, atomic::AtomicUsize};

    pub(in crate::services::discord) fn queued_intervention(
        id: u64,
        text: impl Into<String>,
    ) -> crate::services::turn_orchestrator::Intervention {
        use crate::services::turn_orchestrator::{Intervention, InterventionMode};
        use serenity::all::{MessageId, UserId};
        Intervention {
            author_id: UserId::new(7),
            author_is_bot: false,
            message_id: MessageId::new(id),
            queued_generation: 1,
            source_message_ids: vec![MessageId::new(id)],
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            text: text.into(),
            mode: InterventionMode::Soft,
            created_at: std::time::Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        }
    }

    pub(crate) fn make_shared_data_for_tests() -> Arc<SharedData> {
        make_shared_data_for_tests_with_storage(None)
    }

    pub(crate) fn make_shared_data_for_tests_with_storage(
        pg_pool: Option<sqlx::PgPool>,
    ) -> Arc<SharedData> {
        make_shared_data_for_tests_with_barrier(pg_pool, Arc::new(AtomicUsize::new(0)))
    }

    pub(in crate::services) fn make_shared_data_for_tests_with_barrier(
        pg_pool: Option<sqlx::PgPool>,
        shutdown_remaining: Arc<AtomicUsize>,
    ) -> Arc<SharedData> {
        make_shared_data_for_tests_with_ports(
            pg_pool,
            shutdown_remaining,
            ROUTER_PORTS,
            super::RUNTIME_PORTS,
        )
    }

    #[cfg(unix)]
    pub(crate) struct StoredRuntime {
        authority: crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot,
        base: std::path::PathBuf,
    }

    #[cfg(unix)]
    impl StoredRuntime {
        pub(crate) fn at(root: &std::path::Path) -> Self {
            let base = root.canonicalize().unwrap();
            let authority =
                adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
            Self { authority, base }
        }

        pub(crate) fn attach(&self, shared: &SharedData) {
            use crate::services::discord::shared_state::ChannelOwners;
            use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
            let namespace = format!("{}/{}", shared.provider.as_str(), shared.token_hash);
            let root = ActivationRoot::activate(&self.authority, &self.base, &namespace, || Ok(()))
                .unwrap();
            let owners = ChannelOwners::new(root).unwrap();
            assert!(shared.restart.native_channel_owners.set(owners).is_ok());
        }

        pub(crate) async fn restart(&self, previous: Arc<SharedData>) -> Arc<SharedData> {
            use crate::test_support::wait::{WAIT_CAP, poll_within};
            let mut next = make_shared_data_for_tests_with_storage(previous.pg_pool.clone());
            let data = Arc::get_mut(&mut next).unwrap();
            data.provider = previous.provider.clone();
            data.token_hash = previous.token_hash.clone();
            let mut previous =
                Some(previous).filter(|old| old.restart.native_channel_owners.get().is_some());
            poll_within(
                async || {
                    previous = previous.take().and_then(|old| Arc::try_unwrap(old).err());
                    previous.as_ref().map_or(Ok(()), |old| {
                        Err(format!("predecessor SharedData strong references (including rig): {}", Arc::strong_count(old)))
                    })
                },
                WAIT_CAP,
                "stored runtime predecessor release (inspect live-turn notice, reaction drain, registry)",
            ).await.unwrap();
            self.attach(&next);
            next
        }
    }
}
