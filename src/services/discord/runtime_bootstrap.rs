use super::catch_up::tenure_gate::boot_catch_up;
use super::{health, *};
use crate::services::cluster::node_registry::GatewayWaiterGuard;

mod boot_sigterm;
mod deferred_restart;
mod framework_setup;
mod gateway_handback_breaker;
#[cfg(test)]
mod gateway_handback_integration_tests;
mod gateway_lease;
mod gateway_lease_recovery;
#[cfg(test)]
mod gateway_lease_recovery_tests;
mod gateway_runtime;
mod intake;
#[cfg(unix)]
mod intake_delivery_reconciler;
mod intake_delivery_sweep;
#[cfg(all(test, target_os = "linux"))]
#[cfg(unix)]
#[path = "herdr_terminate/missing_marker_tests.rs"]
mod missing_marker_tests;
mod o_writer_host;
#[cfg(test)]
pub(super) use o_writer_host::local_custody;
mod orphan_recovery;
mod owner_cleanup;
pub(super) mod owner_execution;
mod queued_placeholders;
mod queued_recovery;

#[cfg(all(test, unix))]
pub(in crate::services::discord) async fn restore_queued_and_inflight_for_tests(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) -> Vec<(ChannelId, MessageId, MessageId)> {
    queued_recovery::restore_queued_and_inflight_work(http, shared, provider).await
}

pub(in crate::services::discord) use queued_recovery::complete_active_reconcile;

mod recovery_flush;
mod restored_state;
mod session_gc;
mod shared_data;
#[cfg(all(test, unix))]
pub(crate) use shared_data::shared_data_without_policy_for_tests;
mod shutdown;
mod spawns;
#[cfg(all(test, unix))]
pub(in crate::services::discord) use spawns::commit_restart_for_tests;
mod startup_doctor;

pub(in crate::services::discord) use self::framework_setup::run_bot_build_slash_commands;
use self::framework_setup::run_bot_framework_setup;
use self::gateway_handback_breaker::GatewayHandbackBreaker;
use self::gateway_lease::{
    GatewayLeaseOutcome, run_bot_acquire_gateway_lease, run_bot_spawn_gateway_lease_keepalive,
};
pub(crate) use self::gateway_lease::{GatewayReleaseError, request_gateway_release};
use self::gateway_lease_recovery::spawn_standby_gateway_retry;
use self::gateway_runtime::run_bot_start_gateway_runtime;
use self::intake::run_bot_maybe_spawn_intake_worker;
#[allow(unused_imports)]
pub(in crate::services::discord) use self::queued_placeholders::{
    FilteredQueuedPlaceholders, StalePlaceholderDeleter, collect_live_queue_message_ids,
    delete_stale_queued_placeholder_cards, delete_stale_queued_placeholder_cards_with,
    filter_restored_queued_placeholders,
};
pub(in crate::services::discord) use self::restored_state::{
    restore_model_overrides, restored_model_overrides,
};
#[cfg(test)]
pub(in crate::services::discord) use self::shared_data::test_fixture;
use self::shared_data::{
    ProcessLifecycleCounters, RestoredSessionState, RuntimeServices, UiFeatureFlags,
    run_bot_build_shared_data,
};
use self::shutdown::{run_bot_run_gateway_backend, run_bot_spawn_sigterm_handler};
#[allow(unused_imports)]
use self::{orphan_recovery::*, restored_state::*, session_gc::*, startup_doctor::*};

pub(crate) struct RunBotContext {
    pub(crate) replay_restart:
        Option<crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot>,
    pub(crate) global_active: Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) global_finalizing: Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) shutdown_remaining: Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) startup_reconcile_remaining: Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) startup_doctor_started: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) health_registry: Arc<health::HealthRegistry>,
    pub(crate) api_port: u16,
    pub(crate) pg_pool: Option<sqlx::PgPool>,
    /// #3805 P2: two-message panel rollout gate (default OFF). Scaffolding —
    /// threaded from config into shared UI state, not read by any path in PR-A.
    pub(crate) two_message_panel_enabled: bool,
}

pub(super) fn discord_gateway_intents() -> serenity::GatewayIntents {
    serenity::GatewayIntents::GUILDS
        | serenity::GatewayIntents::GUILD_MESSAGES
        | serenity::GatewayIntents::DIRECT_MESSAGES
        | serenity::GatewayIntents::MESSAGE_CONTENT
}

/// #5254 D4④ (P2-3 disposition Δ28): the in-process commit latch's storage.
///
/// Both builds run the same `OnceLock` set/get, but what the cfg splits is the
/// *scope*, not merely the location: production keeps one process-global cell,
/// a test binary keeps one per thread. `OnceLock` cannot be reset in-process,
/// so a single global cell would make every commit case in the binary
/// order-dependent and libtest's parallel threads would decide that order;
/// `cargo test` gives each test a thread, so thread-local storage is exactly
/// the isolation unit.
///
/// The honest cost is larger than "no unit test observes the production cell".
/// Two of D4④'s three read sites — the guard `Drop` and the non-final provider
/// loop — exist precisely to read the latch from a task *other* than the one
/// that committed (§11-4), and under the test twin such a cross-task read is
/// unreproducible in principle: each thread opens its own cell, so the
/// process-global one-shot those callers depend on is not what any test
/// observes. `spawns_tests` covers what can be covered from both sides — a
/// subprocess test drives the real commit path in a dedicated process, and a
/// source assertion pins the shape below. ERRATUM §E8.1 is what keeps that gap
/// from being load-bearing: no rollback site treats a `None` latch as a
/// conclusion any more.
#[cfg(not(test))]
fn with_commit_latch<R>(scope: impl FnOnce(&std::sync::OnceLock<String>) -> R) -> R {
    static COMMIT_LATCH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    scope(&COMMIT_LATCH)
}

#[cfg(test)]
fn with_commit_latch<R>(scope: impl FnOnce(&std::sync::OnceLock<String>) -> R) -> R {
    thread_local! {
        static COMMIT_LATCH: std::sync::OnceLock<String> = const { std::sync::OnceLock::new() };
    }
    COMMIT_LATCH.with(|latch| scope(latch))
}

/// Record `nonce` as this process's committed restart. `true` for the first
/// caller only; the point of no return happens once, so the latch is one-shot.
pub(super) fn latch_commit(nonce: &str) -> bool {
    with_commit_latch(|latch| latch.set(nonce.to_owned()).is_ok())
}

/// The nonce this process committed, if it has passed the point of no return.
pub(super) fn committed_nonce() -> Option<String> {
    with_commit_latch(|latch| latch.get().cloned())
}

fn bot_boot_settings() -> crate::config::Config {
    crate::config::runtime_config()
}

#[cfg(test)]
#[path = "runtime_bootstrap/snapshot_reader_tests.rs"]
mod snapshot_reader_tests;

#[cfg(unix)]
fn agy_imessage_writer(
    provider: &ProviderKind,
    destination: u64,
) -> Option<crate::services::imsg_reply::agy_input::WriterGate> {
    use crate::services::imsg_reply::agy_input::{WriterGate, WriterSelection};
    use crate::services::tui_o::{cutover, ownership, writer::agy_delivery::idle_scan_complete};
    let enabled = crate::services::agy_acp::ENABLED.load(std::sync::atomic::Ordering::Relaxed);
    if !crate::services::agy_acp::plan::allows_input(enabled, provider, true, false) {
        return None;
    }
    let ready = || {
        let target = cutover::boot_snapshot()?.agy_target(destination)?;
        crate::services::turn_host::recorded_endpoint(destination, target.logical_channel())?;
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

/// Entry point: start the Discord bot
pub(crate) async fn run_bot(token: &str, provider: ProviderKind, context: RunBotContext) {
    #[cfg(unix)]
    if provider == ProviderKind::Antigravity {
        crate::services::imsg_reply::agy_input::install_writer_lookup(agy_imessage_writer);
    }
    crate::services::legacy_body_census::ensure_ready().await;
    if crate::services::codex::codex_source_mode_snapshot()
        == crate::services::codex::CodexSourceMode::Invalid
    {
        tracing::error!("invalid Codex source mode; new Codex launches are refused");
    }
    let RunBotContext {
        replay_restart,
        global_active,
        global_finalizing,
        shutdown_remaining,
        startup_reconcile_remaining,
        startup_doctor_started,
        health_registry,
        api_port,
        pg_pool,
        two_message_panel_enabled,
    } = context;

    if let Some(bot_name) = should_skip_agent_runtime_launch(token) {
        run_startup_diagnostic_after_reconcile_barrier(
            startup_reconcile_remaining,
            startup_doctor_started,
            health_registry,
            api_port,
        )
        .await;
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] ⏭ BOT-LAUNCH: skipping utility bot '{}' in run_bot() — not mapped to any agent channel",
            bot_name
        );
        shutdown_remaining.fetch_sub(1, Ordering::AcqRel);
        return;
    }

    let token_hash = crate::utils::discord::discord_token_hash(token);

    // Phase 5.1 of intake-node-routing (issue #2007): build SharedData before
    // resolving the gateway lease. Confirmed gateway and standby roles start
    // the intake worker after the lease result is known; a failed acquisition
    // must not leave a detached, health-blind worker behind.
    super::internal_api::init(api_port, pg_pool.clone());

    // Initialize debug logging from environment variable
    claude::init_debug_from_env();
    super::single_message_panel_enabled();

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

    // Cleanup stale Discord uploads on process start
    cleanup_old_uploads(UPLOAD_MAX_AGE);

    let provider_for_error = provider.clone();
    let provider_for_framework = provider.clone();
    let startup_reconcile_remaining_for_client_start = startup_reconcile_remaining.clone();
    let startup_doctor_started_for_client_start = startup_doctor_started.clone();
    let health_registry_for_client_start = health_registry.clone();

    let restored_model_overrides = restored_model_overrides(&bot_settings);
    let restored_node_overrides: Vec<(ChannelId, String)> = bot_settings
        .channel_node_overrides
        .iter()
        .filter_map(|(channel_id, instance_id)| {
            channel_id
                .parse::<u64>()
                .ok()
                .map(|id| (ChannelId::new(id), instance_id.clone()))
        })
        .collect();
    health::inspect_channel_home_seed_at_boot(
        &health_registry,
        &provider,
        &token_hash,
        pg_pool.as_ref(),
        &restored_node_overrides,
    )
    .await;
    let restored_fast_mode_channels =
        restored_fast_mode_enabled_channels_for_provider(&bot_settings, &provider);
    let restored_fast_mode_reset_entries = restored_fast_mode_reset_entries(&bot_settings);
    let restored_fast_mode_reset_channels = restored_fast_mode_reset_channels(&bot_settings);
    let restored_codex_goals_channels = restored_codex_goals_enabled_channels(&bot_settings);
    let restored_codex_goals_reset_channels = restored_codex_goals_reset_channels(&bot_settings);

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
        UiFeatureFlags {
            two_message_panel_enabled,
        },
        RestoredSessionState {
            model_overrides: &restored_model_overrides,
            node_overrides: &restored_node_overrides,
            fast_mode_channels: &restored_fast_mode_channels,
            fast_mode_reset_entries: &restored_fast_mode_reset_entries,
            fast_mode_reset_channels: &restored_fast_mode_reset_channels,
            codex_goals_channels: &restored_codex_goals_channels,
            codex_goals_reset_channels: &restored_codex_goals_reset_channels,
        },
    );
    if let Some(root) = replay_restart {
        let _ = shared.restart.replay_restart.set(root);
    }
    let _ = shared.http.cached_bot_token.set(token.to_string());
    // Sole boot owner of loader-verdict row retirement: every runtime shape
    // passes here after the generation is allocated and before any mint surface.
    // Only the utility branch leaves earlier: it builds no runtime or mint surface. Its
    // doctor handles only health-registered runtimes, which register after their reaper.
    if !queued_recovery::prepare_native_boot(&shared, &provider).await {
        return;
    }
    // Turn mode is fixed before the relay restores pending starts for the channels it confirms.
    let tui_o =
        crate::services::tui_o::shadow::tap::TuiOConfig::or_default(boot_config.tui_o.as_ref());
    let confirmed =
        super::tui_direct_pending_start::turn_retirement::confirm_at_boot(&provider, Some(tui_o));
    super::turn_presence::supervisor::register(&provider, &confirmed);
    super::tui_prompt_relay::spawn_tui_prompt_relay(shared.clone(), provider.clone());

    // Presence sends only after the token is set, and only where turn mode is configured.
    if tui_o.turn.selects_any() {
        super::turn_presence::supervisor::spawn(shared.clone(), provider.clone());
    }

    if !modules.gateway {
        health_registry
            .register_worker(provider.as_str().to_string(), shared.clone())
            .await;
        spawns::run_bot_spawn_execution_runtime_tasks(&shared, &provider);
        run_bot_spawn_sigterm_handler(&shared, provider.clone());
        o_writer_host::spawn_execution(&shared, &provider, Some(tui_o));
        // REST workers persist the same mailbox state as Gateway runtimes.
        // Restore it before polling new intake; never replay Discord history.
        queued_recovery::restore_worker_queues(&shared, &provider).await;
        super::tui_prompt_relay::restore_pending_starts(&shared);
        run_bot_maybe_spawn_intake_worker(&shared, &provider);
        run_startup_diagnostic_after_reconcile_barrier_for_provider(
            &provider,
            startup_reconcile_remaining,
            startup_doctor_started,
            health_registry,
            api_port,
        )
        .await;
        // Its poller or SIGTERM handler takes the shutdown slot once; it takes no gateway lease.
        return;
    }

    // Resolve the gateway role before spawning the intake worker. Both gateway
    // and confirmed-standby runtimes start it in observe/enforce mode, while an
    // indeterminate lease failure leaves no health-blind detached worker.
    let mut handback_breaker = GatewayHandbackBreaker::for_owner(provider.as_str(), &token_hash);
    let gateway_outcome = run_bot_acquire_gateway_lease(
        &shared,
        &token_hash,
        &provider,
        &startup_reconcile_remaining,
        &startup_doctor_started,
        &health_registry,
        api_port,
        &mut handback_breaker,
    )
    .await;
    if !gateway_outcome.starts_provider_runtime() {
        gateway_outcome.release_boot_slot(&shared);
        return;
    }

    // #5254 D8: no process lifetime boundary is recorded here any more. The
    // restart poller and the standby lease-retry task attribute persisted and
    // cancelled evidence by nonce equality alone, which does not depend on the
    // wall clock. The files remain owned by the external persistence barrier
    // and are never deleted by the respawned binary.

    let (gateway_lease, gateway_waiter) = match gateway_outcome {
        GatewayLeaseOutcome::Proceed(Some(acquired)) => (Some(acquired.lease), acquired.waiter),
        GatewayLeaseOutcome::Proceed(None) => (None, None),
        GatewayLeaseOutcome::Standby => {
            super::tui_prompt_relay::restore_pending_starts(&shared);
            start_standby_runtime(
                &health_registry,
                &provider,
                &shared,
                tui_o,
                &token_hash,
                handback_breaker,
            )
            .await;
            // Keep the shutdown slot: its poller or SIGTERM handler consumes it exactly once.
            return;
        }
        _ => unreachable!("lease outcomes without a runtime have already released their slot"),
    };

    // Register and fence the gateway runtime before it can admit intake-worker
    // work. The poise setup callback no longer owns marker-poller startup.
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
        startup_reconcile_remaining,
        startup_doctor_started,
        health_registry,
        startup_reconcile_remaining_for_client_start,
        startup_doctor_started_for_client_start,
        health_registry_for_client_start,
        api_port,
        shared,
        gateway_lease,
        gateway_waiter,
        handback_breaker,
        &restored_model_overrides,
        &restored_fast_mode_channels,
    )
    .await;
}

// ── run_bot startup-phase helpers (decomposition of the run_bot
// god-function, issue #3038). These are behavior-preserving extractions:
// each helper runs the exact statements it replaced, in the same order,
// and run_bot calls them in the same order with the same threaded state.
// INITIALIZATION/SPAWN ORDER IS LOAD-BEARING — do not reorder. ──

/// Standby start-up shared by `run_bot` and the restart acceptance test: the marker
/// poller spawned here is what consumes this provider's shutdown-barrier slot.
pub(in crate::services::discord) async fn start_standby_runtime(
    health_registry: &Arc<health::HealthRegistry>,
    provider: &ProviderKind,
    shared: &Arc<SharedData>,
    tui_o: &crate::services::tui_o::shadow::tap::TuiOConfig,
    token_hash: &str,
    handback_breaker: GatewayHandbackBreaker,
) {
    // Register first so detailed health never falls back to an empty, health-blind registry.
    register_standby_and_settle_reconcile(health_registry, provider, shared).await;
    o_writer_host::spawn_execution(shared, provider, Some(tui_o));
    // Standby intake can execute a full turn, so it gets the gateway's marker fence and ack path.
    spawns::run_bot_spawn_execution_runtime_tasks(shared, provider);
    run_bot_spawn_sigterm_handler(shared, provider.clone());
    run_bot_maybe_spawn_intake_worker(shared, provider);
    spawn_standby_gateway_retry(
        shared.clone(),
        token_hash.to_string(),
        provider.clone(),
        handback_breaker,
    )
    .await;
}

/// Registers a standby and settles the reconcile it skips; promotion remains a fenced restart.
pub(in crate::services::discord) async fn register_standby_and_settle_reconcile(
    health_registry: &Arc<health::HealthRegistry>,
    provider: &ProviderKind,
    shared: &Arc<SharedData>,
) {
    health_registry
        .register_standby(provider.as_str().to_string(), shared.clone())
        .await;
    mark_reconcile_complete(shared);
}

#[cfg(test)]
mod bootstrap_tests {
    use super::*;
    use std::collections::{HashMap, HashSet, VecDeque};

    #[cfg(unix)]
    #[test]
    fn boot_pending_start_claims_after_watcher_restore() {
        use crate::services::discord::dl_tmux_watcher_test_host::watcher_install_fixture::fixture;
        use crate::services::discord::task_supervisor::watcher_spawn_observation::Scope;
        use crate::services::discord::tmux::watcher_install_fixture::isolated;
        use crate::services::discord::tui_direct_pending_start as pending;
        use crate::test_support::wait::{WAIT_CAP, poll_within};

        if !isolated(
            module_path!(),
            "boot_pending_start_claims_after_watcher_restore",
        ) {
            return;
        }
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let (fixture, _discord) = fixture(ProviderKind::Claude, 632_520_107).await;
                let shared = &fixture.shared;
                let submitted = Scope::new(shared);
                let channel = fixture.channel.get();
                let record = pending::TuiDirectPendingStart {
                    provider: "claude".into(),
                    channel_id: channel,
                    tmux_session_name: fixture.session.clone(),
                    prompt_text: "continue".into(),
                    anchor_message_id: 632_520_108,
                    lease_relay_owner: "bridge_adapter".into(),
                    lease_runtime_kind: Some("claude_tui".into()),
                    lease_turn_id: Some("deferred-boot".into()),
                    attempt_count: pending::PENDING_START_MAX_CLAIM_ATTEMPTS,
                    ..Default::default()
                };
                pending::persist(&record).unwrap();
                tui_prompt_relay::spawn_tui_prompt_relay(shared.clone(), fixture.provider.clone());
                tokio::task::yield_now().await;
                assert!(shared.tmux_watchers.is_empty());
                assert!(pending::pending_synthetic_start_blocks_idle_kickoff(
                    "claude", channel
                ));
                recovery_flush::restore_watchers_and_pending_starts(&fixture.http, shared).await;
                assert_eq!(submitted.submissions(), 1);
                let row = poll_within(
                    async || {
                        if pending::pending_synthetic_start_present("claude", channel) {
                            return Err("pending start still held".into());
                        }
                        inflight::load_inflight_state_read_only(&fixture.provider, channel)
                            .ok_or_else(|| "missing deferred turn".to_owned())
                    },
                    WAIT_CAP,
                    "restored watcher claims the deferred turn",
                )
                .await
                .unwrap();
                assert_eq!(row.user_msg_id, record.anchor_message_id);
                assert_eq!(
                    row.effective_relay_owner_kind(),
                    inflight::RelayOwnerKind::Watcher
                );
                assert!(pending::records_for_channel("claude", channel).is_empty());
                assert_eq!(submitted.cancel_and_join_all().await.len(), 1);
            });
    }

    fn sorted_channel_ids(channels: Vec<ChannelId>) -> Vec<u64> {
        channels
            .into_iter()
            .map(|channel_id| channel_id.get())
            .collect()
    }

    fn sorted_placeholder_pairs(
        pairs: Vec<((ChannelId, MessageId), MessageId)>,
    ) -> Vec<(u64, u64, u64)> {
        let mut pairs: Vec<(u64, u64, u64)> = pairs
            .into_iter()
            .map(|((channel_id, user_msg_id), placeholder_msg_id)| {
                (
                    channel_id.get(),
                    user_msg_id.get(),
                    placeholder_msg_id.get(),
                )
            })
            .collect();
        pairs.sort_unstable();
        pairs
    }

    fn sorted_stale_cards(cards: Vec<(ChannelId, MessageId, MessageId)>) -> Vec<(u64, u64, u64)> {
        let mut cards: Vec<(u64, u64, u64)> = cards
            .into_iter()
            .map(|(channel_id, user_msg_id, placeholder_msg_id)| {
                (
                    channel_id.get(),
                    user_msg_id.get(),
                    placeholder_msg_id.get(),
                )
            })
            .collect();
        cards.sort_unstable();
        cards
    }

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
    fn restored_settings_filters_sort_parse_and_drop_disabled_entries() {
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
        settings.channel_codex_goals.insert("70".to_string(), true);
        settings.channel_codex_goals.insert("600".to_string(), true);
        settings
            .channel_codex_goals
            .insert("800".to_string(), false);
        settings
            .channel_codex_goals
            .insert("bad-goals".to_string(), true);
        settings
            .channel_codex_goals_reset_pending
            .insert("900".to_string());
        settings
            .channel_codex_goals_reset_pending
            .insert("850".to_string());
        settings
            .channel_codex_goals_reset_pending
            .insert("bad-reset".to_string());

        assert_eq!(
            sorted_channel_ids(restored_fast_mode_enabled_channels_for_provider(
                &settings,
                &ProviderKind::Codex,
            )),
            vec![20, 100]
        );
        assert_eq!(
            restored_fast_mode_reset_entries(&settings),
            vec![
                "400".to_string(),
                "bad-reset-entry".to_string(),
                "claude:400".to_string(),
                "codex:500".to_string(),
            ]
        );
        assert_eq!(
            sorted_channel_ids(restored_fast_mode_reset_channels(&settings)),
            vec![400, 500]
        );
        assert_eq!(
            sorted_channel_ids(restored_codex_goals_enabled_channels(&settings)),
            vec![70, 600]
        );
        assert_eq!(
            sorted_channel_ids(restored_codex_goals_reset_channels(&settings)),
            vec![850, 900]
        );
    }

    #[test]
    fn filter_restored_queued_placeholders_preserves_live_and_reports_stale() {
        let channel_live = ChannelId::new(10);
        let channel_stale = ChannelId::new(20);
        let mut loaded = HashMap::new();
        loaded.insert((channel_live, MessageId::new(100)), MessageId::new(1_000));
        loaded.insert((channel_live, MessageId::new(101)), MessageId::new(1_001));
        loaded.insert((channel_stale, MessageId::new(200)), MessageId::new(2_000));

        let mut live_queue_ids = HashMap::new();
        live_queue_ids.insert(channel_live, HashSet::from([100_u64]));

        let outcome = filter_restored_queued_placeholders(loaded, &live_queue_ids);

        assert_eq!(outcome.stale_count, 2);
        assert_eq!(
            outcome
                .channels_with_stale
                .iter()
                .map(|channel_id| channel_id.get())
                .collect::<HashSet<_>>(),
            HashSet::from([10, 20])
        );
        assert_eq!(
            sorted_placeholder_pairs(outcome.live),
            vec![(10, 100, 1_000)]
        );
        assert_eq!(
            sorted_stale_cards(outcome.stale_cards),
            vec![(10, 101, 1_001), (20, 200, 2_000)]
        );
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

    struct RecordingStalePlaceholderDeleter {
        calls: std::sync::Mutex<Vec<(u64, u64)>>,
        results: std::sync::Mutex<VecDeque<Result<(), String>>>,
    }

    impl RecordingStalePlaceholderDeleter {
        fn new(results: impl IntoIterator<Item = Result<(), String>>) -> Self {
            Self {
                calls: std::sync::Mutex::new(Vec::new()),
                results: std::sync::Mutex::new(results.into_iter().collect()),
            }
        }

        fn calls(&self) -> Vec<(u64, u64)> {
            self.calls
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone()
        }
    }

    impl StalePlaceholderDeleter for RecordingStalePlaceholderDeleter {
        fn delete<'a>(
            &'a self,
            channel_id: ChannelId,
            placeholder_msg_id: MessageId,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>>
        {
            Box::pin(async move {
                self.calls
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .push((channel_id.get(), placeholder_msg_id.get()));
                self.results
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .pop_front()
                    .unwrap_or(Ok(()))
            })
        }
    }

    #[tokio::test]
    async fn delete_stale_queued_placeholder_cards_with_deletes_only_supplied_stale_cards() {
        // #5035: the helper re-gates each card. Neither channel has a mailbox,
        // so both queues are empty and every card is released — the original
        // per-card assertions are unchanged.
        let shared = make_shared_data_for_tests();
        let deleter = RecordingStalePlaceholderDeleter::new([Ok(()), Err("gone".to_string())]);
        let stale_cards = vec![
            (
                ChannelId::new(10),
                MessageId::new(100),
                MessageId::new(1_000),
            ),
            (
                ChannelId::new(20),
                MessageId::new(200),
                MessageId::new(2_000),
            ),
        ];

        delete_stale_queued_placeholder_cards_with(&deleter, &shared, &stale_cards).await;

        assert_eq!(deleter.calls(), vec![(10, 1_000), (20, 2_000)]);

        let empty_deleter = RecordingStalePlaceholderDeleter::new([]);
        delete_stale_queued_placeholder_cards_with(&empty_deleter, &shared, &[]).await;
        assert!(
            empty_deleter.calls().is_empty(),
            "empty stale-card input must preserve all visible cards"
        );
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
        let goals_reset_channel = ChannelId::new(789);
        let restored_model_overrides = vec![(model_only_channel, "gpt-5.5".to_string())];

        let pending = bootstrap_session_reset_pending_channels(
            &restored_model_overrides,
            &[fast_mode_reset_channel],
            &[goals_reset_channel],
        );

        assert!(
            !pending.contains(&model_only_channel),
            "restoring a persisted model override must not force a fresh provider session"
        );
        assert!(pending.contains(&fast_mode_reset_channel));
        assert!(pending.contains(&goals_reset_channel));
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
        std::fs::write(handoff_root.join("1486333430516945008.json"), "{}").unwrap();

        purge_legacy_durable_handoffs();

        assert!(
            !tmp.path().join("runtime").join("discord_handoff").exists(),
            "legacy handoff JSON must be removed without being parsed or consumed"
        );
    }

    /// T-S0-2 (#5449): the standby registration path settles its own reconcile,
    /// so the provider stops reporting `reconcile_in_progress` while it keeps
    /// reporting `gateway_standby`. Before this, the standby branch returned
    /// before `recovery_flush` was spawned and nothing ever called
    /// `mark_reconcile_complete`, so the reason was permanent for the process.
    #[tokio::test]
    pub(super) async fn standby_registration_settles_the_reconcile_obligation() {
        let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
        let registry = Arc::new(health::HealthRegistry::new());
        let shared = crate::services::discord::make_shared_data_for_tests();
        // A real boot starts unreconciled; the test helper starts settled.
        shared
            .restart
            .reconcile_done
            .store(false, Ordering::Release);

        register_standby_and_settle_reconcile(&registry, &ProviderKind::Codex, &shared).await;

        assert!(
            shared.restart.reconcile_done.load(Ordering::Acquire),
            "standby must settle its reconcile: nothing downstream of this branch calls mark_reconcile_complete"
        );
        assert_eq!(registry.registered_provider_count().await, 1);
        let snapshot = serde_json::to_value(
            crate::services::discord::health::build_health_snapshot(&registry).await,
        )
        .expect("serialize standby health");
        // TUI-O writer alarms are process-global and raised by concurrent tests.
        let reasons: Vec<&str> = snapshot["degraded_reasons"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|reason| reason.as_str())
            .filter(|reason| !reason.starts_with("tui_o:"))
            .collect();
        assert_eq!(reasons, ["provider:codex:gateway_standby"]);
    }

    /// The startup doctor observes the registration through the registry's
    /// generation counter, which is what lets a boot that already released the
    /// barrier notice this late registration (#5449).
    #[tokio::test]
    async fn standby_registration_advances_the_observable_generation() {
        let registry = Arc::new(health::HealthRegistry::new());
        let shared = crate::services::discord::make_shared_data_for_tests();
        let before = registry.registration_generation();

        register_standby_and_settle_reconcile(&registry, &ProviderKind::Codex, &shared).await;
        let after_first = registry.registration_generation();
        // Duplicate registration of the same SharedData is ignored, so it must
        // not advertise a registration the registry did not accept.
        register_standby_and_settle_reconcile(&registry, &ProviderKind::Codex, &shared).await;

        assert_eq!(after_first, before + 1);
        assert_eq!(registry.registration_generation(), after_first);
    }
}

#[cfg(test)]
mod restart_lifecycle_characterization_tests {
    //! #3038 S3-0 — characterization tests for the restart-lifecycle cluster
    //! (cluster E) BEFORE the thirteen fields are lifted into
    //! `shared_state::RestartLifecycle`. The same tests passing unchanged
    //! after the move is the behaviour-equivalence proof (the S1
    //! `QueuedPlaceholderState` / S2 `SessionOverrideState` characterization
    //! standard, #3294/#3295 lineage).
    //!
    //! The tests never read `SharedData` fields. State is observed through
    //! the test's own `Arc` handle on the injected process-global
    //! `shutdown_remaining` counter (the `run_bot_build_shared_data`
    //! injection seam used by the real `run_bot`), and behaviour is driven
    //! only through the production function surface:
    //! `run_bot_spawn_deferred_restart_poller` (the deferred-restart marker
    //! poll loop, historically the `restart_ctrl` path) and
    //! `check_deferred_restart`. This is what lets the extraction's
    //! field-path rewiring land without a single test edit.
    //!
    //! Branches that cannot be pinned here, and why:
    //! - the final-provider `std::process::exit(0)` arms (poller,
    //!   `check_deferred_restart`, SIGTERM handler) would kill the test
    //!   runner — every scenario below keeps `shutdown_remaining > 1`;
    //! - the SIGTERM handler itself needs a process signal — its
    //!   `shutdown_counted` CAS + `shutdown_remaining` decrement protocol is
    //!   byte-identical to the poller/`check_deferred_restart` protocol
    //!   pinned here, and the run_bot S0 precedent (word-diff 0 + compile
    //!   gate) covers the unseedable handler body;
    //! - `check_deferred_restart`'s fresh-token decrement branch requires
    //!   `restart_pending == true` with `shutdown_counted == false`, a state
    //!   only the unseedable SIGTERM path produces without writing fields
    //!   directly — it is pinned by a post-move regression test instead
    //!   (`shared_state.rs` S3), where the group path may be used freely.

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

    /// Build a `SharedData` through the production constructor
    /// (`run_bot_build_shared_data`) so the test keeps its own handle on the
    /// injected `shutdown_remaining` counter — exactly how `run_bot` shares
    /// the counter across providers — instead of reading `SharedData` fields.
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
            UiFeatureFlags {
                two_message_panel_enabled: false,
            },
            RestoredSessionState {
                model_overrides: &[],
                node_overrides: &[],
                fast_mode_channels: &[],
                fast_mode_reset_entries: &[],
                fast_mode_reset_channels: &[],
                codex_goals_channels: &[],
                codex_goals_reset_channels: &[],
            },
        )
    }

    // Current-thread runtime driven from a synchronous `#[test]` so the
    // `test_support` env lock is never held across an `.await` inside an
    // async context (await_holding_lock ratchet stays flat — S1/S2 pattern).
    // `start_paused` auto-advance fast-forwards the 10s deferred-restart
    // poll interval instead of sleeping through it in real time.
    fn paused_rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap()
    }

    #[test]
    fn check_deferred_restart_is_noop_without_restart_pending() {
        // #3167 B3: serialize process-global env mutation via the single
        // crate-wide `test_support` lock (no local per-module Mutex).
        let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
        let tmp = tempfile::tempdir().unwrap();
        let _env_guard = isolate_runtime_root(tmp.path());
        let rt = paused_rt();
        rt.block_on(async {
            let shutdown_remaining = Arc::new(AtomicUsize::new(5));
            let shared = build_shared_with_injected_shutdown_remaining(&shutdown_remaining);

            // Decision matrix row 1: no restart pending — the helper must
            // return before touching the shutdown token or the barrier.
            check_deferred_restart(&shared);
            assert_eq!(
                shutdown_remaining.load(Ordering::Acquire),
                5,
                "without restart_pending, check_deferred_restart must not consume the shutdown token"
            );

            // Idempotent: a second poll-loop tick is still a no-op.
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
            // Three providers outstanding: this provider's quick-exit pass
            // must take the count 3 → 2 and stop there (the exit(0) arm is
            // only reachable for the LAST provider, remaining == 1).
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

            // Marker branch: restart_pending + shutting_down are flipped,
            // the shutdown_counted CAS consumes this provider's token, local
            // state is persisted, and shutdown_remaining decrements ONCE.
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

            // Exactly-once: the consumed token blocks every later decrement
            // attempt — give the poller several more (auto-advanced) poll
            // intervals and re-drive the check_deferred_restart surface
            // directly. If the CAS guard regressed, remaining would hit 1.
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

            // Non-final provider must leave the marker on disk for the
            // remaining providers' own quick-exit passes.
            assert!(
                marker.exists(),
                "restart_pending marker is only removed by the final provider's exit arm"
            );
        });
    }
}
