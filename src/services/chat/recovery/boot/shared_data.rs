use super::restored_state::restore_model_overrides;
use crate::services::chat::*;

pub struct RuntimeServices {
    pub(in crate::services::chat) initial_skills: Vec<(String, String)>,
    pub(in crate::services::chat) token_hash: String,
    pub(in crate::services::chat) api_port: u16,
    pub(in crate::services::chat) health_registry: Arc<status::HealthRegistry>,
    pub(in crate::services::chat) live_intakes: Arc<shared_state::LiveIntakes>,
    pub(in crate::services::chat) pg_pool: Option<sqlx::PgPool>,
}

pub struct ProcessLifecycleCounters {
    pub(in crate::services::chat) global_active: Arc<std::sync::atomic::AtomicUsize>,
    pub(in crate::services::chat) global_finalizing: Arc<std::sync::atomic::AtomicUsize>,
    pub(in crate::services::chat) shutdown_remaining: Arc<std::sync::atomic::AtomicUsize>,
}

impl RuntimeServices {
    pub fn new(
        initial_skills: Vec<(String, String)>,
        token_hash: String,
        reconcile: &super::startup_doctor::ReconcileBarrier,
        pg_pool: Option<sqlx::PgPool>,
    ) -> Self {
        Self {
            initial_skills,
            token_hash,
            api_port: reconcile.api_port(),
            health_registry: reconcile.registry().clone(),
            live_intakes: reconcile.live_intakes.clone(),
            pg_pool,
        }
    }
}

impl ProcessLifecycleCounters {
    pub fn new(
        global_active: Arc<std::sync::atomic::AtomicUsize>,
        global_finalizing: Arc<std::sync::atomic::AtomicUsize>,
        shutdown_remaining: Arc<std::sync::atomic::AtomicUsize>,
    ) -> Self {
        Self {
            global_active,
            global_finalizing,
            shutdown_remaining,
        }
    }
}

pub fn run_bot_build_shared_data(
    bot_settings: DiscordBotSettings,
    provider: &ProviderKind,
    services: RuntimeServices,
    counters: ProcessLifecycleCounters,
    restored_model_overrides: &[(ChannelId, String)],
) -> Arc<SharedData> {
    let RuntimeServices {
        initial_skills,
        token_hash,
        api_port,
        health_registry,
        live_intakes,
        pg_pool,
    } = services;
    crate::services::chat::status::runtime_registry::publish_runtime_registry(&health_registry);
    let ProcessLifecycleCounters {
        global_active,
        global_finalizing,
        shutdown_remaining,
    } = counters;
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
            let api_timestamps = health_registry.bots.api_timestamps.clone();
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
        dispatch: DispatchRoutingState::with_live_intakes(live_intakes),
        bot_connected: std::sync::atomic::AtomicBool::new(false),
        overrides: SessionOverrideState {
            model_overrides: {
                let map = dashmap::DashMap::new();
                restore_model_overrides(&map, restored_model_overrides);
                map
            },
            model_session_reset_pending: dashmap::DashSet::new(),
            model_picker_pending: dashmap::DashMap::new(),
        },
        last_message_ids: dashmap::DashMap::new(),
        catch_up_retry_pending: dashmap::DashMap::new(),
        catch_up_scan_in_progress: dashmap::DashMap::new(),
        receiver_gate: crate::services::tui_o::ownership::gate(provider.as_str()),
        tenure_gate: Default::default(),
        http: RuntimeHttpCache::default(),
        token_hash,
        health_registry: std::sync::Arc::downgrade(&health_registry),
        known_slash_commands: tokio::sync::OnceCell::new(),
        turn_completion_events: tokio::sync::broadcast::channel(
            crate::services::chat::turn_completion_events::TURN_COMPLETION_EVENT_BUS_CAPACITY,
        )
        .0,
        turn_view_reconciler: crate::services::chat::marks::TurnViewReconciler::default(),
        #[cfg(any(test, feature = "test-support"))]
        owner_wake: SharedData::wake_owner_drive,
        #[cfg(all(unix, any(test, feature = "test-support")))]
        attach_restarted_hosted_source: None,
        runtime_ports: health_registry.bots.runtime,
    })
}

#[cfg(test)]
#[path = "shared_data/tests"]
pub(in crate::services::chat) mod tests {
    use super::super::restored_state::restored_model_overrides;
    use super::*;

    pub(in crate::services::chat) fn shared_data_without_policy_for_tests(
        registry: &Arc<status::HealthRegistry>,
        pg_pool: Option<sqlx::PgPool>,
        settings: DiscordBotSettings,
        #[cfg(unix)] owner_wake: Option<fn(&Arc<SharedData>, ChannelId)>,
    ) -> Arc<SharedData> {
        let models = restored_model_overrides(&settings);
        let shared = run_bot_build_shared_data(
            settings,
            &ProviderKind::Claude,
            RuntimeServices {
                initial_skills: Vec::new(),
                token_hash: "registry-bootstrap".to_owned(),
                api_port: 9,
                health_registry: registry.clone(),
                live_intakes: Arc::default(),
                pg_pool,
            },
            ProcessLifecycleCounters {
                global_active: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                global_finalizing: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                shutdown_remaining: Arc::new(std::sync::atomic::AtomicUsize::new(1)),
            },
            &models,
        );
        #[cfg(unix)]
        let mut shared = shared;
        #[cfg(unix)]
        if let Some(wake) = owner_wake {
            Arc::get_mut(&mut shared).unwrap().owner_wake = wake;
        }
        shared
    }

    struct RestoreRegistry(Option<Arc<status::HealthRegistry>>);

    impl Drop for RestoreRegistry {
        fn drop(&mut self) {
            let restored = self.0.take().unwrap_or_else(|| {
                Arc::new(crate::services::chat::outbound::registry::new_registry())
            });
            crate::services::chat::status::runtime_registry::publish_runtime_registry(&restored);
            runtime_store::set_process_generation_for_tests(None);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn restored_fast_reset_is_consumed_once_per_provider_pg() {
        use crate::services::chat::{
            actions::control::reset_provider_session_if_pending as reset,
            admin_host_guard::tests::Recorder,
            host_defer_gate::tests::{map_channel, postgres},
            shared_state::ManagedReset,
        };
        use ProviderKind::{Antigravity, Claude, Codex};

        let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _hosts = crate::config::session_hosts::force_for_test(None, &[]);
        let discord = Recorder::start().await;
        let _rest = crate::services::chat::state::test_rest::install(discord.http.clone());
        let [parent, inherited, own] = [930701, 930702, 930703].map(ChannelId::new);
        let token = "test-token";
        let codex = format!("CoDeX:{parent}");
        let agy = format!("{}:{parent}", Antigravity.as_str());
        let invalid = "bad-reset-entry".to_string();
        DiscordBotSettings {
            channel_fast_modes: [(parent.to_string(), true), (own.to_string(), false)].into(),
            channel_model_overrides: [(own.to_string(), "sonnet".into())].into(),
            channel_fast_mode_reset_pending: [
                parent.to_string(),
                codex.clone(),
                agy.clone(),
                invalid.clone(),
            ]
            .into(),
            ..Default::default()
        }
        .try_save_bot_settings(token)
        .unwrap();
        let (db, pool) = postgres().await;
        let _restore = RestoreRegistry(status::runtime_registry::runtime_registry());
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        let shared = shared_data_without_policy_for_tests(
            &registry,
            Some(pool.clone()),
            load_bot_settings(token),
            None,
        );
        shared.http.cached_bot_token.set(token.into()).unwrap();
        map_channel(&shared, parent, "fast-parent").await;
        map_channel(&shared, inherited, "fast-thread").await;
        let input = async |channel, provider: &ProviderKind| {
            let parent = (channel != parent).then_some(parent);
            let store = shared.feature_settings_channel_id(channel, parent).await;
            reset(
                crate::services::chat::outbound::channel::turn_io(&discord.http),
                &shared,
                provider,
                channel,
                store,
                None,
            )
            .await
        };
        assert_eq!(input(own, &Claude).await, None);
        let transition = shared.session_transition_locks.lock(inherited);
        let busy = transition.lock().await;
        assert!(matches!(
            input(inherited, &Claude).await,
            Some(ManagedReset::Refused(_))
        ));
        drop(busy);
        let pending = || load_bot_settings(token).channel_fast_mode_reset_pending;
        for (channel, provider) in [
            (inherited, Claude),
            (parent, Codex),
            (inherited, Antigravity),
        ] {
            let first = input(channel, &provider).await;
            assert!(matches!(first, Some(ManagedReset::Applied(_))), "{first:?}");
            assert_eq!(input(channel, &provider).await, None);
            if provider == Claude {
                assert_eq!(
                    pending(),
                    [codex.clone(), agy.clone(), invalid.clone()].into()
                );
            }
        }
        assert_eq!(pending(), [invalid].into());
        pool.close().await;
        db.drop().await;
    }
}
