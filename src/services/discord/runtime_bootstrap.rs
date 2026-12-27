use super::catch_up::tenure_gate::boot_catch_up;
use super::{health, *};
use crate::services::cluster::node_registry::GatewayWaiterGuard;

mod boot_sigterm;
mod commit_latch;
pub(super) use commit_latch::{committed_nonce, latch_commit};
mod deferred_restart;
mod gateway_handback_breaker;
#[cfg(test)]
mod gateway_handback_integration_tests;
mod gateway_lease;
mod gateway_lease_recovery;
#[cfg(test)]
mod gateway_lease_recovery_tests;
mod gateway_runtime;
mod instance;
mod intake;
mod intake_delivery_sweep;
mod o_writer_host;
mod orphan_recovery;
mod owner_cleanup;
pub(super) mod owner_execution;
mod queued_recovery;

#[cfg(all(test, unix))]
pub(in crate::services::discord) async fn restore_queued_and_inflight_for_tests(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) {
    queued_recovery::restore_queued_work(http, shared, provider).await
}

pub(in crate::services::discord) use queued_recovery::{
    complete_active_reconcile, register_candidates,
};

mod recovery_flush;
mod restored_state;
mod session_gc;
mod shared_data;
mod shutdown;
mod spawns;
mod startup_doctor;

use self::framework_setup::run_bot_framework_setup;
use self::gateway_handback_breaker::GatewayHandbackBreaker;
use self::gateway_lease::{
    GatewayLeaseOutcome, run_bot_acquire_gateway_lease, run_bot_spawn_gateway_lease_keepalive,
};
pub(crate) use self::gateway_lease::{GatewayReleaseError, request_gateway_release};
use self::gateway_lease_recovery::spawn_standby_gateway_retry;
use self::gateway_runtime::run_bot_start_gateway_runtime;
use self::intake::run_bot_maybe_spawn_intake_worker;
pub(in crate::services::discord) use self::restored_state::{
    restore_model_overrides, restored_model_overrides,
};
#[cfg(test)]
pub(in crate::services::discord) use self::shared_data::test_fixture;
use self::shared_data::{ProcessLifecycleCounters, RuntimeServices, run_bot_build_shared_data};
use self::shutdown::{run_bot_run_gateway_backend, run_bot_spawn_sigterm_handler};
#[allow(unused_imports)]
use self::{orphan_recovery::*, restored_state::*, session_gc::*, startup_doctor::*};

mod framework_setup {
    use super::*;

    pub(super) async fn run_bot_framework_setup(
        ctx: &serenity::Context,
        ready: &serenity::Ready,
        framework: &poise::Framework<Data, Error>,
        shared: Arc<SharedData>,
        provider_for_setup: ProviderKind,
        token_owned: String,
        reconcile: Arc<ReconcileBarrier>,
    ) -> Result<Data, Error> {
        let commands = &framework.options().commands;
        if !commands.is_empty() {
            for guild in &ready.guilds {
                commands::registration::register(ctx, guild.id, commands).await;
            }
        }
        tracing::info!("  ✓ Bot connected");
        shared
            .bot_connected
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = shared.http.cached_serenity_ctx.set(ctx.clone());
        let health_registry_for_setup = &reconcile.health_registry;
        super::super::chat_cards::recover(&shared, health_registry_for_setup);
        super::super::decisions::worker::spawn(&shared, health_registry_for_setup.clone());
        super::super::user_pairing::spawn(&shared);
        super::spawn_turn_completion_idle_queue_listener(
            shared.clone(),
            provider_for_setup.clone(),
        );
        health_registry_for_setup
            .register_http(provider_for_setup.as_str().to_string(), ctx.http.clone())
            .await;

        super::spawns::run_bot_spawn_skills_hot_reload(&shared, &provider_for_setup);

        super::recovery_flush::run_bot_spawn_recovery_and_flush_restart_reports(
            ctx,
            &shared,
            &provider_for_setup,
            &reconcile,
        );
        super::spawns::run_bot_spawn_periodic_catch_up(
            ctx.http.clone(),
            &shared,
            &provider_for_setup,
        );

        super::spawns::run_bot_spawn_upload_cleanup(&provider_for_setup);

        super::spawns::run_bot_spawn_stale_session_gc(shared.clone());
        super::intake_delivery_sweep::spawn_intake_delivery_sweep(shared.clone());

        Ok(Data {
            shared,
            token: token_owned,
            provider: provider_for_setup,
        })
    }
}

#[async_trait::async_trait]
trait StartupDoctorEffects: Send + Sync + 'static {
    async fn record_skip(&self);
    async fn run_now(&self);
    async fn upgrade_skip(&self);
}

pub(crate) struct ReconcileBarrier {
    remaining: std::sync::atomic::AtomicUsize,
    started: std::sync::atomic::AtomicBool,
    health_registry: Arc<health::HealthRegistry>,
    api_port: u16,
    effects: Arc<dyn StartupDoctorEffects>,
}

struct GatewayLeaseTask {
    join: tokio::task::JoinHandle<()>,
    gate: Arc<crate::services::tui_o::ownership::OwnershipGate>,
    run: u64,
}

pub(crate) struct RunBotContext {
    #[cfg(unix)]
    pub(crate) native_clear_ports:
        fn() -> adk_discord::services::discord::shared_state::NativeClearPorts,
    pub(crate) replay_restart:
        Option<crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot>,
    pub(crate) global_active: Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) global_finalizing: Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) shutdown_remaining: Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) reconcile: Arc<ReconcileBarrier>,
    pub(crate) pg_pool: Option<sqlx::PgPool>,
}

#[cfg(all(test, unix))]
pub(crate) async fn routine_gateway_for_test(
    pool: &sqlx::PgPool,
    token_hash: &str,
) -> crate::db::postgres::AdvisoryLockLease {
    gateway_lease::try_acquire_discord_gateway_lease(pool, token_hash, &ProviderKind::Claude)
        .await
        .unwrap()
        .unwrap()
}

impl health::HealthRegistry {
    pub(crate) fn start_command_bot(
        self: &Arc<Self>,
        cluster: &crate::services::cluster::node_registry::ClusterRuntime,
        config: &crate::config::Config,
    ) -> Option<tokio::task::JoinHandle<()>> {
        if !command_bot_enabled() {
            return None;
        }
        let Some(guild) = config
            .onboarding
            .effective_guild_id(&config.discord)
            .and_then(|s| s.trim().parse::<serenity::GuildId>().ok())
        else {
            tracing::error!("Command gateway requires a configured guild");
            return None;
        };
        let bot = gateway_runtime::CommandBot::new(self.clone(), cluster.clone(), guild);
        Some(task_supervisor::spawn_observed(
            "command_gateway",
            bot.start(),
        ))
    }
}

fn command_bot_enabled() -> bool {
    crate::utils::env_flag("AGENTDESK_COMMAND_BOT", false)
        && !crate::config::test_instance::requested()
}

pub(super) fn discord_gateway_intents() -> serenity::GatewayIntents {
    serenity::GatewayIntents::GUILDS
        | serenity::GatewayIntents::GUILD_MESSAGES
        | serenity::GatewayIntents::DIRECT_MESSAGES
        | serenity::GatewayIntents::MESSAGE_CONTENT
}

fn bot_boot_settings() -> crate::config::Config {
    crate::config::runtime_config()
}

#[cfg(test)]
#[path = "runtime_bootstrap/snapshot_reader_tests.rs"]
mod snapshot_reader_tests;

#[cfg(unix)]
pub(super) fn agy_imessage_writer(
    provider: &ProviderKind,
    destination: u64,
    logical_channel: u64,
) -> Option<crate::services::imsg_reply::agy_input::WriterGate> {
    use crate::services::imsg_reply::agy_input::{WriterGate, WriterSelection};
    use crate::services::tui_o::{cutover, ownership, writer::agy_delivery::idle_scan_complete};
    let enabled = crate::services::agy_acp::ENABLED.load(std::sync::atomic::Ordering::Relaxed);
    if !crate::services::agy_acp::plan::allows_input(enabled, provider) {
        return None;
    }
    crate::services::turn_host::recorded_endpoint(destination, logical_channel)?;
    let ready = || {
        let target = cutover::boot_snapshot()?.agy_target(destination)?;
        let root = crate::config::runtime_root()?;
        if !idle_scan_complete(&root) {
            return None;
        }
        let generation =
            std::num::NonZeroU64::new(ownership::gate(provider.as_str()).current().epoch()?)?;
        Some(WriterSelection {
            root,
            destination,
            logical_channel: target.logical_channel(),
            generation,
        })
    };
    Some(WriterGate::from_selection(destination, ready()))
}

pub(crate) async fn run_bot(token: &str, provider: ProviderKind, context: RunBotContext) {
    #[cfg(unix)]
    if provider == ProviderKind::Antigravity {
        crate::services::imsg_reply::agy_input::install_writer_lookup(agy_imessage_writer);
    }
    let RunBotContext {
        #[cfg(unix)]
        native_clear_ports,
        replay_restart,
        global_active,
        global_finalizing,
        shutdown_remaining,
        reconcile,
        pg_pool,
    } = context;

    let health_registry = &reconcile.health_registry;
    let api_port = reconcile.api_port;

    if let Some(bot_name) = should_skip_agent_runtime_launch(token) {
        reconcile.arrive(None).await;
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] ⏭ BOT-LAUNCH: skipping utility bot '{}' in run_bot() — not mapped to any agent channel",
            bot_name
        );
        shutdown_remaining.fetch_sub(1, Ordering::AcqRel);
        return;
    }

    let token_hash = crate::utils::discord::discord_token_hash(token);

    super::internal_api::init(api_port, pg_pool.clone());

    let mut bot_settings = load_bot_settings(token);
    bot_settings.provider = provider.clone();

    match bot_settings.owner_user_id {
        Some(owner_id) => tracing::info!("  ✓ Owner: {owner_id}"),
        None => tracing::info!(
            "  ⚠ Human-user authorization is disabled until discord.owner_id is configured (including in allow-all mode)"
        ),
    }

    let initial_skills = scan_skills(&provider, None);
    let skill_count = initial_skills.len();
    tracing::info!(
        "  ✓ {} bot ready — Skills loaded: {}",
        provider.display_name(),
        skill_count
    );

    let boot_config = bot_boot_settings();
    let modules = boot_config.cluster.runtime_profile.modules();

    let _gateway_candidate = if let Some(pool) = pg_pool.as_ref().filter(|_| modules.gateway) {
        let candidate =
            crate::services::cluster::intake_worker_capabilities::GatewayCandidate::register(
                provider.as_str(),
                &token_hash,
            );
        if boot_config.cluster.enabled {
            let instance_id =
                crate::services::cluster::node_registry::resolve_instance_id(&boot_config.cluster);
            if let Err(error) =
                crate::services::cluster::node_registry::refresh_worker_node_runtime_capabilities(
                    pool,
                    &instance_id,
                )
                .await
            {
                tracing::warn!(%error, "GATEWAY-LEASE: could not publish startup candidate");
            }
        }
        Some(candidate)
    } else {
        None
    };

    cleanup_old_uploads(UPLOAD_MAX_AGE);

    let provider_for_error = provider.clone();
    let provider_for_framework = provider.clone();

    let restored_model_overrides = restored_model_overrides(&bot_settings);
    let fast_mode_count = restored_fast_mode_count(&bot_settings.channel_fast_modes);

    owner_execution::prepare(&provider, pg_pool.as_ref()).await;
    let shared = run_bot_build_shared_data(
        bot_settings,
        &provider,
        RuntimeServices {
            initial_skills,
            token_hash: token_hash.clone(),
            api_port,
            health_registry: health_registry.clone(),
            pg_pool,
        },
        ProcessLifecycleCounters {
            global_active,
            global_finalizing,
            shutdown_remaining: shutdown_remaining.clone(),
        },
        &restored_model_overrides,
    );
    if let Some(root) = replay_restart {
        let _ = shared.restart.replay_restart.set(root);
    }
    let _ = shared.http.cached_bot_token.set(token.to_string());
    super::task_supervisor::spawn_observed("global_stop", super::global_stop::follow(&shared));
    if !reconcile
        .native_boot(
            &shared,
            queued_recovery::prepare_native_boot(
                &shared,
                &provider,
                #[cfg(unix)]
                native_clear_ports,
            ),
        )
        .await
    {
        return;
    }
    let tui_o =
        crate::services::tui_o::shadow::tap::TuiOConfig::or_default(boot_config.tui_o.as_ref());
    let confirmed = super::turn_retirement::confirm_at_boot(&provider, Some(tui_o));
    super::turn_presence::supervisor::register(&provider, &confirmed);
    super::tui_prompt_relay::spawn_tui_prompt_relay(shared.clone(), provider.clone());

    if tui_o.turn.selects_any() {
        super::turn_presence::supervisor::spawn(shared.clone(), provider.clone());
    }
    #[cfg(unix)]
    super::session_choice::spawn(&shared, &provider);

    if !modules.gateway {
        health_registry
            .register_worker(provider.as_str().to_string(), shared.clone())
            .await;
        spawns::run_bot_spawn_execution_runtime_tasks(&shared, &provider);
        run_bot_spawn_sigterm_handler(&shared, provider.clone());
        o_writer_host::spawn_execution(&shared, &provider, Some(tui_o));
        queued_recovery::restore_worker_queues(&shared, &provider).await;
        run_bot_maybe_spawn_intake_worker(&shared, &provider);
        reconcile.arrive(Some(&provider)).await;
        return;
    }

    let mut handback_breaker = GatewayHandbackBreaker::for_owner(provider.as_str(), &token_hash);
    let gateway_outcome = run_bot_acquire_gateway_lease(
        &shared,
        &token_hash,
        &provider,
        &reconcile,
        &mut handback_breaker,
    )
    .await;
    if !gateway_outcome.starts_provider_runtime() {
        gateway_outcome.release_boot_slot(&shared);
        return;
    }

    let (gateway_lease, gateway_waiter) = match gateway_outcome {
        GatewayLeaseOutcome::Proceed(Some(acquired)) => (Some(acquired.lease), acquired.waiter),
        GatewayLeaseOutcome::Proceed(None) => (None, None),
        GatewayLeaseOutcome::Standby => {
            start_standby_runtime(
                health_registry,
                &provider,
                &shared,
                tui_o,
                &token_hash,
                handback_breaker,
            )
            .await;
            return;
        }
        _ => unreachable!("lease outcomes without a runtime have already released their slot"),
    };

    health_registry
        .register(provider.as_str().to_string(), shared.clone())
        .await;
    spawns::run_bot_spawn_execution_runtime_tasks(&shared, &provider);
    run_bot_maybe_spawn_intake_worker(&shared, &provider);
    let pg_gateway = gateway_lease.is_some();
    o_writer_host::spawn(&shared, &provider, Some(tui_o), pg_gateway);
    run_bot_spawn_sigterm_handler(&shared, provider.clone());

    run_bot_start_gateway_runtime(
        token,
        provider,
        provider_for_error,
        provider_for_framework,
        reconcile,
        shared,
        gateway_lease,
        gateway_waiter,
        handback_breaker,
        &restored_model_overrides,
        fast_mode_count,
    )
    .await;
}

pub(in crate::services::discord) async fn start_standby_runtime(
    health_registry: &Arc<health::HealthRegistry>,
    provider: &ProviderKind,
    shared: &Arc<SharedData>,
    tui_o: &crate::services::tui_o::shadow::tap::TuiOConfig,
    token_hash: &str,
    handback_breaker: GatewayHandbackBreaker,
) {
    register_standby_and_settle_reconcile(health_registry, provider, shared, || {
        o_writer_host::spawn_execution(shared, provider, Some(tui_o));
        spawns::run_bot_spawn_execution_runtime_tasks(shared, provider);
        run_bot_spawn_sigterm_handler(shared, provider.clone());
    })
    .await;
    run_bot_maybe_spawn_intake_worker(shared, provider);
    spawn_standby_gateway_retry(
        shared.clone(),
        token_hash.to_string(),
        provider.clone(),
        handback_breaker,
    )
    .await;
}

pub(in crate::services::discord) async fn register_standby_and_settle_reconcile(
    health_registry: &Arc<health::HealthRegistry>,
    provider: &ProviderKind,
    shared: &Arc<SharedData>,
    start_runtime: impl FnOnce(),
) {
    health_registry
        .register_standby(provider.as_str().to_string(), shared.clone())
        .await;
    start_runtime();
    queued_recovery::restore_standby_queues(shared, provider).await;
    mark_reconcile_complete(shared);
}

#[cfg(test)]
mod bootstrap_tests {
    use super::*;

    #[test]
    fn startup_doctor_barrier_arrive_decrements_once_until_release() {
        let remaining = std::sync::atomic::AtomicUsize::new(2);
        let started = std::sync::atomic::AtomicBool::new(false);

        assert_eq!(
            startup_doctor_barrier_arrive(&remaining, &started),
            StartupDoctorBarrier::Waiting(1)
        );
        assert_eq!(remaining.load(std::sync::atomic::Ordering::Acquire), 1);
        assert!(!started.load(std::sync::atomic::Ordering::Acquire));

        assert_eq!(
            startup_doctor_barrier_arrive(&remaining, &started),
            StartupDoctorBarrier::Released
        );
        assert_eq!(remaining.load(std::sync::atomic::Ordering::Acquire), 0);
        assert!(started.load(std::sync::atomic::Ordering::Acquire));

        assert_eq!(
            startup_doctor_barrier_arrive(&remaining, &started),
            StartupDoctorBarrier::AlreadyReleased
        );
        assert_eq!(
            remaining.load(std::sync::atomic::Ordering::Acquire),
            0,
            "arriving after release must not decrement below zero"
        );
    }

    #[test]
    fn startup_doctor_barrier_arrive_handles_prestarted_release_once() {
        let remaining = std::sync::atomic::AtomicUsize::new(1);
        let started = std::sync::atomic::AtomicBool::new(true);

        assert_eq!(
            startup_doctor_barrier_arrive(&remaining, &started),
            StartupDoctorBarrier::AlreadyReleased
        );
        assert_eq!(
            remaining.load(std::sync::atomic::Ordering::Acquire),
            0,
            "the final waiter still consumes exactly one remaining slot"
        );

        assert_eq!(
            startup_doctor_barrier_arrive(&remaining, &started),
            StartupDoctorBarrier::AlreadyReleased
        );
        assert_eq!(remaining.load(std::sync::atomic::Ordering::Acquire), 0);
    }

    #[test]
    fn restored_settings_count_only_enabled_channels_and_parse_reset_keys() {
        let mut settings = DiscordBotSettings::default();
        settings.channel_fast_modes.insert("20".to_string(), true);
        settings.channel_fast_modes.insert("100".to_string(), true);
        settings.channel_fast_modes.insert("200".to_string(), false);
        settings
            .channel_fast_modes
            .insert("not-a-channel".to_string(), true);
        settings
            .channel_fast_mode_reset_pending
            .insert("codex:500".to_string());
        settings
            .channel_fast_mode_reset_pending
            .insert("400".to_string());
        settings
            .channel_fast_mode_reset_pending
            .insert("claude:400".to_string());
        settings
            .channel_fast_mode_reset_pending
            .insert("bad-reset-entry".to_string());

        assert_eq!(restored_fast_mode_count(&settings.channel_fast_modes), 2);
        let (entries, channels) = restored_fast_mode_resets(&settings);
        let mut entries: Vec<_> = entries.into_iter().collect();
        entries.sort_unstable();
        assert_eq!(
            entries,
            vec![
                "400".to_string(),
                "bad-reset-entry".to_string(),
                "claude:400".to_string(),
                "codex:500".to_string(),
            ]
        );
        let mut channels: Vec<_> = channels.into_iter().map(|id| id.get()).collect();
        channels.sort_unstable();
        assert_eq!(channels, vec![400, 500]);
    }

    #[test]
    fn reaction_status_removal_cannot_cancel_gateway_contract() {
        let intents = discord_gateway_intents();
        assert!(
            !intents.contains(serenity::GatewayIntents::GUILD_MESSAGE_REACTIONS),
            "guild reaction events must stay unsubscribed so status removal cannot cancel work"
        );
        assert!(
            !intents.contains(serenity::GatewayIntents::DIRECT_MESSAGE_REACTIONS),
            "DM reaction events must stay unsubscribed so status removal cannot cancel work"
        );

        let expected = serenity::GatewayIntents::GUILDS
            | serenity::GatewayIntents::GUILD_MESSAGES
            | serenity::GatewayIntents::DIRECT_MESSAGES
            | serenity::GatewayIntents::MESSAGE_CONTENT;
        assert_eq!(intents, expected);
    }

    #[tokio::test(flavor = "current_thread", start_paused = false)]
    async fn wait_for_local_http_bind_returns_quickly_when_port_is_bound() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        let port = listener.local_addr().expect("local addr").port();
        let started = std::time::Instant::now();
        wait_for_local_http_bind(port).await;
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "bound port should resolve well under the {:?} bind timeout (elapsed {:?})",
            STARTUP_DOCTOR_HTTP_BIND_TIMEOUT,
            started.elapsed()
        );
        drop(listener);
    }

    #[test]
    fn bootstrap_session_reset_pending_excludes_restored_model_overrides() {
        let model_only_channel = ChannelId::new(123);
        let fast_mode_reset_channel = ChannelId::new(456);
        let mut settings = DiscordBotSettings::default();
        settings
            .channel_model_overrides
            .insert(model_only_channel.to_string(), "gpt-5.5".into());
        settings
            .channel_fast_mode_reset_pending
            .insert(fast_mode_reset_channel.to_string());
        let (_, pending) = restored_fast_mode_resets(&settings);

        assert!(
            !pending.contains(&model_only_channel),
            "restoring a persisted model override must not force a fresh provider session"
        );
        assert!(pending.contains(&fast_mode_reset_channel));
    }

    #[test]
    fn legacy_durable_handoff_cleanup_removes_retired_json_tree() {
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let previous_root = std::env::var_os("AGENTDESK_ROOT_DIR");
        struct EnvReset(Option<std::ffi::OsString>);
        impl Drop for EnvReset {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(value) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", value) },
                    None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
                }
            }
        }
        let _reset = EnvReset(previous_root);

        let tmp = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", tmp.path()) };
        let handoff_root = tmp
            .path()
            .join("runtime")
            .join("discord_handoff")
            .join("codex");
        std::fs::create_dir_all(&handoff_root).unwrap();
        std::fs::write(handoff_root.join("1485729474715000000.json"), "{}").unwrap();

        purge_legacy_durable_handoffs();

        assert!(
            !tmp.path().join("runtime").join("discord_handoff").exists(),
            "legacy handoff JSON must be removed without being parsed or consumed"
        );
    }

    #[tokio::test]
    pub(super) async fn standby_registration_settles_the_reconcile_obligation() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
        let registry = Arc::new(health::HealthRegistry::new());
        let shared = crate::services::discord::make_shared_data_for_tests();
        shared
            .restart
            .reconcile_done
            .store(false, Ordering::Release);

        register_standby_and_settle_reconcile(&registry, &ProviderKind::Codex, &shared, || {})
            .await;

        assert!(
            shared.restart.reconcile_done.load(Ordering::Acquire),
            "standby must settle its reconcile: nothing downstream of this branch calls mark_reconcile_complete"
        );
        assert_eq!(registry.registered_provider_count().await, 1);
        let snapshot = serde_json::to_value(
            crate::services::discord::health::build_health_snapshot(&registry).await,
        )
        .expect("serialize standby health");
        let reasons: Vec<&str> = snapshot["degraded_reasons"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|reason| reason.as_str())
            .filter(|reason| !reason.starts_with("tui_o:"))
            .collect();
        assert_eq!(reasons, ["provider:codex:gateway_standby"]);
    }

    #[tokio::test]
    async fn standby_registration_advances_the_observable_generation() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let registry = Arc::new(health::HealthRegistry::new());
        let shared = crate::services::discord::make_shared_data_for_tests();
        let before = registry.registration_generation();

        register_standby_and_settle_reconcile(&registry, &ProviderKind::Codex, &shared, || {})
            .await;
        let after_first = registry.registration_generation();
        register_standby_and_settle_reconcile(&registry, &ProviderKind::Codex, &shared, || {})
            .await;

        assert_eq!(after_first, before + 1);
        assert_eq!(registry.registration_generation(), after_first);
    }
}

#[cfg(test)]
mod restart_lifecycle_characterization_tests {

    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct RuntimeRootIsolationGuard {
        _env: crate::config::TestEnvVarGuard,
    }

    impl Drop for RuntimeRootIsolationGuard {
        fn drop(&mut self) {
            runtime_store::set_process_generation_for_tests(None);
        }
    }

    fn isolate_runtime_root(tmp: &std::path::Path) -> RuntimeRootIsolationGuard {
        RuntimeRootIsolationGuard {
            _env: crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_ROOT_DIR",
                tmp,
            ),
        }
    }

    fn build_shared_with_injected_shutdown_remaining(
        shutdown_remaining: &Arc<AtomicUsize>,
    ) -> Arc<SharedData> {
        let health_registry = Arc::new(health::HealthRegistry::new());
        run_bot_build_shared_data(
            DiscordBotSettings::default(),
            &ProviderKind::Claude,
            RuntimeServices {
                initial_skills: Vec::new(),
                token_hash: "s3-restart-characterization-token-hash".to_string(),
                api_port: 9,
                health_registry,
                pg_pool: None,
            },
            ProcessLifecycleCounters {
                global_active: Arc::new(AtomicUsize::new(0)),
                global_finalizing: Arc::new(AtomicUsize::new(0)),
                shutdown_remaining: shutdown_remaining.clone(),
            },
            &[],
        )
    }

    fn paused_rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap()
    }

    #[test]
    fn check_deferred_restart_is_noop_without_restart_pending() {
        let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = isolate_runtime_root(tmp.path());
        let rt = paused_rt();
        rt.block_on(async {
            let shutdown_remaining = Arc::new(AtomicUsize::new(5));
            let shared = build_shared_with_injected_shutdown_remaining(&shutdown_remaining);

            check_deferred_restart(&shared);
            assert_eq!(
                shutdown_remaining.load(Ordering::Acquire),
                5,
                "without restart_pending, check_deferred_restart must not consume the shutdown token"
            );

            check_deferred_restart(&shared);
            assert_eq!(shutdown_remaining.load(Ordering::Acquire), 5);
        });
    }

    #[test]
    fn deferred_restart_poller_consumes_marker_token_and_decrements_exactly_once() {
        let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = isolate_runtime_root(tmp.path());
        let rt = paused_rt();
        rt.block_on(async {
            let shutdown_remaining = Arc::new(AtomicUsize::new(3));
            let shared = build_shared_with_injected_shutdown_remaining(&shutdown_remaining);

            let root = crate::config::runtime_root().expect("runtime root override");
            std::fs::create_dir_all(&root).unwrap();
            let marker = root.join("restart_pending");
            std::fs::write(
                &marker,
                "nonce=s3-characterization\nversion=v0.0.0-s3-characterization\n",
            )
            .unwrap();

            spawns::run_bot_spawn_deferred_restart_poller(&shared, &ProviderKind::Claude);

            let mut decremented = false;
            for _ in 0..400 {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                if shutdown_remaining.load(Ordering::Acquire) == 2 {
                    decremented = true;
                    break;
                }
            }
            assert!(
                decremented,
                "deferred-restart poller must decrement the injected shutdown_remaining via the marker quick-exit path"
            );

            for _ in 0..400 {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            assert_eq!(
                shutdown_remaining.load(Ordering::Acquire),
                2,
                "shutdown_counted must hold the poller to a single shutdown_remaining decrement"
            );
            check_deferred_restart(&shared);
            assert_eq!(
                shutdown_remaining.load(Ordering::Acquire),
                2,
                "a consumed shutdown token must make check_deferred_restart a no-op (poll-loop + SIGTERM double-run guard)"
            );

            assert!(
                marker.exists(),
                "restart_pending marker is only removed by the final provider's exit arm"
            );
        });
    }
}
