use super::catch_up::boot_catch_up;
use crate::services::chat::outbound::bot_http;
use poise::serenity_prelude as serenity;

use super::{status, *};
use crate::services::cluster::node_registry::GatewayWaiterGuard;

#[path = "../chat/recovery/boot/sigterm.rs"]
pub mod boot_sigterm;
#[path = "../chat/recovery/boot/commit_latch.rs"]
pub mod commit_latch;
pub(super) use commit_latch::{committed_nonce, latch_commit};
#[path = "answer_host.rs"]
pub mod answer_host;
#[path = "../chat/recovery/boot/deferred_restart.rs"]
pub mod deferred_restart;
#[path = "connect/gateway_handback_breaker.rs"]
mod gateway_handback_breaker;
#[cfg(test)]
#[path = "connect/gateway_handback_integration_tests.rs"]
mod gateway_handback_integration_tests;
#[path = "connect/gateway_lease.rs"]
pub mod gateway_lease;
#[path = "connect/gateway_lease_recovery.rs"]
mod gateway_lease_recovery;
#[cfg(test)]
#[path = "connect/gateway_lease_recovery_tests.rs"]
mod gateway_lease_recovery_tests;
#[path = "connect/gateway_runtime.rs"]
mod gateway_runtime;
#[path = "../chat/recovery/boot/instance.rs"]
pub mod instance;
#[path = "../chat/input/boot.rs"]
mod intake;
#[path = "../chat/input/delivery_sweep.rs"]
pub mod intake_delivery_sweep;
#[path = "../chat/input/boot_native.rs"]
pub mod native_input;
#[path = "../chat/recovery/boot/orphans.rs"]
pub mod orphan_recovery;
#[path = "../chat/recovery/boot/owner_cleanup.rs"]
pub mod owner_cleanup;
#[path = "../chat/recovery/boot/owner_execution.rs"]
pub mod owner_execution;
#[path = "../chat/recovery/boot/queued.rs"]
mod queued_recovery;
#[path = "../chat/recovery/boot/queued_held.rs"]
pub mod queued_recovery_held;

#[cfg(all(any(test, feature = "test-support"), unix))]
pub use queued_recovery::restore_queued_work;

pub(in crate::services::chat) use queued_recovery::{
    complete_active_reconcile, register_candidates,
};

#[path = "connect/recovery_flush.rs"]
mod recovery_flush;
#[path = "../chat/recovery/boot/restored_state.rs"]
pub mod restored_state;
#[path = "../chat/recovery/boot/session_gc.rs"]
pub mod session_gc;
#[path = "../chat/recovery/boot/shared_data.rs"]
mod shared_data;
#[path = "connect/shutdown.rs"]
mod shutdown;
#[path = "connect/spawns.rs"]
pub mod spawns;
#[path = "../chat/recovery/boot/startup_doctor.rs"]
mod startup_doctor;

use self::framework_setup::run_bot_framework_setup;
pub use self::gateway_handback_breaker::GatewayHandbackBreaker;
use self::gateway_lease::{
    GatewayLeaseOutcome, run_bot_acquire_gateway_lease, run_bot_spawn_gateway_lease_keepalive,
};
use self::gateway_lease_recovery::spawn_standby_gateway_retry;
use self::gateway_runtime::run_bot_start_gateway_runtime;
use self::intake::run_bot_maybe_spawn_intake_worker;
pub(in crate::services::chat) use self::restored_state::{
    restore_model_overrides, restored_model_overrides,
};
use self::shared_data::{ProcessLifecycleCounters, RuntimeServices, run_bot_build_shared_data};
use self::shutdown::{run_bot_run_gateway_backend, run_bot_spawn_sigterm_handler};
#[allow(unused_imports)]
use self::{orphan_recovery::*, restored_state::*, session_gc::*, startup_doctor::*};

#[path = "connect/framework_setup"]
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
                actions::registration::register(ctx, guild.id, commands).await;
            }
        }
        tracing::info!("  ✓ Bot connected");
        shared
            .bot_connected
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = shared.http.gateway.set(bot_http::connection(ctx.clone()));
        let health_registry_for_setup = &reconcile.health_registry;
        super::super::button_cards::recover(&shared, health_registry_for_setup);
        super::super::decisions::worker::spawn(
            &shared,
            health_registry_for_setup.clone(),
            bot_http::clients(health_registry_for_setup).clone(),
        );
        super::super::user_pairing::spawn(&shared);
        super::spawn_turn_completion_idle_queue_listener(
            shared.clone(),
            provider_for_setup.clone(),
        );
        bot_http::clients(health_registry_for_setup)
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

pub use self::startup_doctor::ReconcileBarrier;

pub struct GatewayLeaseTask {
    pub join: tokio::task::JoinHandle<()>,
    gate: Arc<crate::services::tui_o::ownership::OwnershipGate>,
    run: u64,
}

pub struct RunBotContext {
    pub replay_restart: Option<crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot>,
    pub global_active: Arc<std::sync::atomic::AtomicUsize>,
    pub global_finalizing: Arc<std::sync::atomic::AtomicUsize>,
    pub shutdown_remaining: Arc<std::sync::atomic::AtomicUsize>,
    pub reconcile: Arc<ReconcileBarrier>,
    pub pg_pool: Option<sqlx::PgPool>,
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub async fn routine_gateway_for_test(
    pool: &sqlx::PgPool,
    token_hash: &str,
) -> crate::db::postgres::AdvisoryLockLease {
    gateway_lease::try_acquire_discord_gateway_lease(pool, token_hash, &ProviderKind::Claude)
        .await
        .unwrap()
        .unwrap()
}

pub fn start_command_bot(
    registry: &Arc<status::HealthRegistry>,
    cluster: &crate::services::cluster::node_registry::ClusterRuntime,
    pool: Option<sqlx::PgPool>,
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
    let bot = gateway_runtime::CommandBot::new(registry.clone(), cluster.clone(), guild, pool);
    Some(task_supervisor::spawn_observed(
        "command_gateway",
        bot.start(),
    ))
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

#[cfg(unix)]
pub fn install_agy_imessage_writer() {
    crate::services::imsg_reply::agy_input::install_writer_lookup(agy_imessage_writer);
}

#[cfg(unix)]
fn agy_imessage_writer(
    provider: &ProviderKind,
    destination: u64,
) -> Option<crate::services::imsg_reply::agy_input::WriterGate> {
    use crate::services::imsg_reply::agy_input::{WriterGate, WriterSelection};
    use crate::services::{
        chat::agy_delivery::idle_scan_complete,
        tui_o::{cutover, ownership},
    };
    let enabled = crate::services::agy_acp::ENABLED.load(std::sync::atomic::Ordering::Relaxed);
    if !crate::services::agy_acp::plan::allows_input(enabled, provider) {
        return None;
    }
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

pub async fn run_bot(token: &str, provider: ProviderKind, context: RunBotContext) {
    #[cfg(unix)]
    if provider == ProviderKind::Antigravity {
        install_agy_imessage_writer();
    }
    let RunBotContext {
        replay_restart,
        global_active,
        global_finalizing,
        shutdown_remaining,
        reconcile,
        pg_pool,
    } = context;

    let health_registry = &reconcile.health_registry;
    let api_port = reconcile.api_port();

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

    super::local_api::init(api_port, pg_pool.clone());

    let mut bot_settings = load_bot_settings(token);
    bot_settings.provider = provider.clone();

    match bot_settings.owner_user_id {
        Some(owner_id) => tracing::info!("  ✓ Owner: {owner_id}"),
        None => tracing::info!(
            "  ⚠ Human-user authorization is disabled until discord.owner_id is configured (including in allow-all mode)"
        ),
    }

    let initial_skills = super::skills_scan::scan_project_skills(&provider, None);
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
            queued_recovery::prepare_native_boot(&shared, &provider),
        )
        .await
    {
        return;
    }
    let tui_o =
        crate::services::tui_o::shadow::tap::TuiOConfig::or_default(boot_config.tui_o.as_ref());
    let confirmed = super::turn_retirement::confirm_at_boot(&provider, Some(tui_o));
    super::watch::supervisor::register(&provider, &confirmed);
    super::terminal::spawn_tui_prompt_relay(shared.clone(), provider.clone());

    super::watch::typing::spawn(&shared, &provider);
    if tui_o.turn.selects_any() {
        super::watch::supervisor::spawn(shared.clone(), provider.clone());
    }
    #[cfg(unix)]
    super::session_choice::spawn(&shared, &provider);

    if !modules.gateway {
        health_registry
            .register_worker(provider.as_str().to_string(), shared.clone())
            .await;
        spawns::run_bot_spawn_execution_runtime_tasks(&shared, &provider);
        run_bot_spawn_sigterm_handler(&shared, provider.clone());
        answer_host::spawn_execution(&shared, &provider, Some(tui_o));
        spawns::run_bot_spawn_recorded_recovery(&shared).await;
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
    answer_host::spawn(&shared, &provider, Some(tui_o), pg_gateway);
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

pub(in crate::services::chat) async fn start_standby_runtime(
    health_registry: &Arc<status::HealthRegistry>,
    provider: &ProviderKind,
    shared: &Arc<SharedData>,
    tui_o: &crate::services::tui_o::shadow::tap::TuiOConfig,
    token_hash: &str,
    handback_breaker: GatewayHandbackBreaker,
) {
    spawns::run_bot_spawn_recorded_recovery(shared).await;
    register_standby_and_settle_reconcile(health_registry, provider, shared, || {
        answer_host::spawn_execution(shared, provider, Some(tui_o));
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

pub(in crate::services::chat) async fn register_standby_and_settle_reconcile(
    health_registry: &Arc<status::HealthRegistry>,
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
#[path = "connect/bootstrap_tests"]
mod bootstrap_tests {
    use super::*;

    #[tokio::test]
    pub(super) async fn standby_registration_settles_the_reconcile_obligation() {
        let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        let shared = crate::services::chat::make_shared_data_for_tests();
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
            crate::services::chat::status::build_health_snapshot(&registry).await,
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
}

#[cfg(test)]
#[path = "connect/restart_lifecycle_characterization_tests"]
mod restart_lifecycle_characterization_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct ResetProcessGeneration;

    impl Drop for ResetProcessGeneration {
        fn drop(&mut self) {
            runtime_store::set_process_generation_for_tests(None);
        }
    }

    fn build_shared_with_injected_shutdown_remaining(
        shutdown_remaining: &Arc<AtomicUsize>,
    ) -> Arc<SharedData> {
        let health_registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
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
    fn deferred_restart_poller_consumes_marker_token_and_decrements_exactly_once() {
        let _generation = ResetProcessGeneration;
        let rt = paused_rt();
        rt.block_on(async {
            let shutdown_remaining = Arc::new(AtomicUsize::new(3));
            let shared = build_shared_with_injected_shutdown_remaining(&shutdown_remaining);

            let root = crate::config::runtime_root().unwrap();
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
