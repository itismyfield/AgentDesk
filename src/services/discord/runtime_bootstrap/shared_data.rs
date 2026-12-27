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

pub(super) fn run_bot_build_shared_data(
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
        pg_pool,
    } = services;
    crate::services::discord::health::runtime_registry::publish_runtime_registry(&health_registry);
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
            model_session_reset_pending: dashmap::DashSet::new(),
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
pub(crate) fn shared_data_without_policy_for_tests(
    registry: &Arc<health::HealthRegistry>,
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
        Arc::get_mut(&mut shared).unwrap().router_ports.owner_wake = wake;
    }
    shared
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

#[cfg(test)]
mod tests {
    use super::*;

    struct RestoreRegistry(Option<Arc<health::HealthRegistry>>);

    impl Drop for RestoreRegistry {
        fn drop(&mut self) {
            let restored = self
                .0
                .take()
                .unwrap_or_else(|| Arc::new(health::HealthRegistry::new()));
            crate::services::discord::health::runtime_registry::publish_runtime_registry(&restored);
            runtime_store::set_process_generation_for_tests(None);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn restored_fast_reset_is_consumed_once_per_provider_pg() {
        use crate::services::discord::{
            admin_host_guard::{ManagedReset, tests::Recorder},
            commands::{ProviderSettingsExt, reset_provider_session_if_pending as reset},
            host_defer_gate::tests::{map_channel, postgres},
        };
        use ProviderKind::{Antigravity, Claude, Codex};

        let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _hosts = crate::config::session_hosts::force_for_test(None, &[]);
        let discord = Recorder::start().await;
        let _rest = shared_state::test_rest::install(discord.http.clone());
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
        let _restore = RestoreRegistry(health::runtime_registry::runtime_registry());
        let registry = Arc::new(health::HealthRegistry::new());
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
            reset(&discord.http, &shared, provider, channel, store, None).await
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

    #[test]
    fn shared_data_publishes_runtime_registry_without_policy_engine() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _restore =
            RestoreRegistry(crate::services::discord::health::runtime_registry::runtime_registry());
        let registry = Arc::new(health::HealthRegistry::new());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        let allocations = EngineRuntime::record_allocations_for_tests();
        let shared = shared_data_without_policy_for_tests(
            &registry,
            None,
            DiscordBotSettings::default(),
            #[cfg(unix)]
            None,
        );
        assert_original_engine_allocation(allocations, &shared);
        let published = crate::services::discord::health::runtime_registry::runtime_registry()
            .expect("runtime registry must be published without a policy engine");
        assert!(Arc::ptr_eq(&published, &registry));
        let shared_registry = health::registry_for(&shared)
            .expect("caller retains its registry while the runtime lives");
        assert!(Arc::ptr_eq(&shared_registry, &registry));

        let replacement = Arc::new(health::HealthRegistry::new());
        crate::services::discord::health::runtime_registry::publish_runtime_registry(&replacement);
        let republished = crate::services::discord::health::runtime_registry::runtime_registry();
        assert!(Arc::ptr_eq(&republished.unwrap(), &replacement));
        drop(replacement);
        assert!(crate::services::discord::health::runtime_registry::runtime_registry().is_none());
    }

    fn assert_original_engine_allocation(
        allocations: crate::services::discord::health::state::AllocationRecorder,
        shared: &Arc<SharedData>,
    ) {
        let recorded = allocations.finish();
        assert_eq!(recorded.len(), 1, "one runtime allocation per constructor");
        assert!(std::ptr::eq(
            recorded[0].as_ptr(),
            Arc::as_ptr(&shared.engine)
        ));
    }

    fn assert_engine_runtime_identity(shared: &Arc<SharedData>) {
        use crate::services::discord::health::state::EngineRuntime;
        let through_shared: &EngineRuntime = shared.as_ref();
        assert!(std::ptr::eq(through_shared, shared.engine.as_ref()));
        let retained = Arc::clone(&shared.engine);
        assert!(Arc::ptr_eq(&retained, &shared.engine));
        assert!(std::ptr::eq(
            &shared.session_transition_locks,
            &retained.session_transition_locks
        ));
        assert!(std::ptr::eq(&shared.skills_cache, &retained.skills_cache));
        assert!(std::ptr::eq(&shared.last_turn_at, &retained.last_turn_at));
        assert!(std::ptr::eq(&shared.provider, &retained.provider));
        assert!(std::ptr::eq(&shared.api_port, &retained.api_port));
        assert!(std::ptr::eq(&shared.pg_pool, &retained.pg_pool));
        assert!(std::ptr::eq(&shared.core, &retained.core));
        assert!(std::ptr::eq(&shared.mailboxes, &retained.mailboxes));
        assert_eq!(Arc::strong_count(&retained), 2);
    }

    #[tokio::test]
    async fn shared_data_requires_postgres_fixture() {
        use crate::test_support::wait::{WAIT_CAP, await_within};

        let pg_test = concat!(
            module_path!(),
            "::engine_runtime_both_constructors_preserve_pool_and_policy_pg"
        )
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .unwrap();
        let output = await_within(
            tokio::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", pg_test, "--nocapture"])
                .env_remove("POSTGRES_TEST_DATABASE_URL_BASE")
                .env_remove("AGENTDESK_REQUIRE_PG")
                .kill_on_drop(true)
                .output(),
            WAIT_CAP,
        )
        .await
        .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && stderr.contains("POSTGRES_TEST_DATABASE_URL_BASE required"),
            "expected a missing PostgreSQL fixture failure, got {}\n{}\n{stderr}",
            output.status,
            String::from_utf8_lossy(&output.stdout)
        );
    }

    #[tokio::test]
    async fn engine_runtime_both_constructors_preserve_pool_and_policy_pg() {
        let base = crate::db::postgres::postgres_test_database_url_base().expect(
            "POSTGRES_TEST_DATABASE_URL_BASE required for the SharedData constructor PG test",
        ); // agentdesk-audit: allow-unwrap — test-only fixture requires an explicitly configured PostgreSQL base
        let root = crate::config::TestRuntimeRootGuard::new();
        let restore =
            RestoreRegistry(crate::services::discord::health::runtime_registry::runtime_registry());
        let database =
            std::env::var("POSTGRES_TEST_ADMIN_DB").unwrap_or_else(|_| "postgres".into());
        let pool = crate::db::postgres::connect_test_pool_with_max_connections(
            &format!("{base}/{database}"),
            "engine runtime ownership",
            1,
        )
        .await
        .unwrap();
        let original_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&pool)
            .await
            .unwrap();
        let original_size = pool.size();
        for configured in [None, Some(pool.clone())] {
            let registry = Arc::new(health::HealthRegistry::new());
            let initial_skills = vec![("retained".into(), "prompt skill".into())];
            let allocations = EngineRuntime::record_allocations_for_tests();
            let shared = run_bot_build_shared_data(
                DiscordBotSettings::default(),
                &ProviderKind::Codex,
                RuntimeServices {
                    initial_skills: initial_skills.clone(),
                    token_hash: "engine-ownership".into(),
                    api_port: 8192,
                    health_registry: registry.clone(),
                    pg_pool: configured.clone(),
                },
                ProcessLifecycleCounters {
                    global_active: Arc::new(0.into()),
                    global_finalizing: Arc::new(0.into()),
                    shutdown_remaining: Arc::new(1.into()),
                },
                &[],
            );
            assert_original_engine_allocation(allocations, &shared);
            let allocations = EngineRuntime::record_allocations_for_tests();
            let fixture = make_shared_data_for_tests_with_storage(configured.clone());
            assert_original_engine_allocation(allocations, &fixture);
            assert_engine_runtime_identity(&shared);
            assert_engine_runtime_identity(&fixture);
            assert!(shared.engine.core.lock().await.sessions.is_empty());
            assert!(fixture.engine.core.lock().await.sessions.is_empty());
            assert!(shared.engine.mailboxes.snapshot_all().await.is_empty());
            assert!(fixture.engine.mailboxes.snapshot_all().await.is_empty());
            assert!(!Arc::ptr_eq(&shared.engine, &fixture.engine));
            assert_eq!(shared.engine.provider, ProviderKind::Codex);
            assert_eq!(shared.engine.api_port, 8192);
            assert_eq!(*shared.engine.skills_cache.read().await, initial_skills);
            assert_eq!(shared.pg_pool.is_some(), configured.is_some());
            assert_eq!(fixture.engine.pg_pool.is_some(), configured.is_some());
            if configured.is_some() {
                for stored in [
                    &shared.pg_pool,
                    &shared.engine.pg_pool,
                    &fixture.pg_pool,
                    &fixture.engine.pg_pool,
                ] {
                    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                        .fetch_one(stored.as_ref().unwrap())
                        .await
                        .unwrap();
                    assert_eq!(pid, original_pid);
                }
            }
            assert_eq!(pool.size(), original_size);
        }
        pool.close().await;
        drop(restore);
        drop(root);
    }
}
