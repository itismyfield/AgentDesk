use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Instant;

use poise::serenity_prelude as serenity;
use serde::Serialize;
use serenity::ChannelId;

use super::SharedData;
use crate::domain::bot_role::UtilityBotRole;
use crate::services::provider::ProviderKind;

// #3038 Phase A: `health.rs` is the module root — the `HealthRegistry` core
// (provider/bot-HTTP registration, token rotation, channel-aware runtime
// lookup). The former 2.9k-line monolith body lives in the submodules below
// as verbatim function moves:
//   * `runtime_resolve` — bot-HTTP resolution + direct channel runtime resolver pair
//   * `headless_turn` — headless agent-turn reserve/start API
//   * `outbound::{send_target,send_gate,manual_delivery,send_api}` — manual
//     send-to-agent/outbound dispatch, re-exported here for compatibility
pub(in crate::services::discord) mod boot_hold;
mod consumer_ports;
pub(super) use consumer_ports::registry_for;
#[cfg(not(feature = "test-support"))]
pub(crate) use consumer_ports::resume_ports;
#[cfg(feature = "test-support")]
pub use consumer_ports::resume_ports;
mod headless_turn;
pub(in crate::services::discord) mod liveness_authority;
macro_rules! __upper_host_vis_29 {
    ($v0:vis) => {
$v0 mod mailbox;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_29!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_29!(pub(in crate::services::discord));
mod managed_reset_port;
#[cfg(not(feature = "test-support"))]
pub(crate) use managed_reset_port::slot_row_host_refusal;
#[cfg(feature = "test-support")]
pub use managed_reset_port::slot_row_host_refusal;
macro_rules! __upper_host_vis_32 {
    ($v0:vis) => {
$v0 mod o_transition;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_32!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_32!(pub(crate));
mod provider_probe;
macro_rules! __upper_host_vis_34 {
    ($v0:vis) => {
$v0 mod runtime_registry;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_34!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_34!(pub(crate));
// #5071 T4-B2c (4987 S1): the relay-reachability observation library and
// task. Unix-gated because its transcript coordinate is the `(dev, ino)`
// file identity of 4987 §-1.3, and no stable Windows equivalent exists through
// `std::fs::Metadata`; the relay transport it observes (`session_relay_sink`)
// is `#[cfg(unix)]` already. It records facts only: the B2c observation task
// writes obligations to the ledger, and `snapshot.rs` calls
// `reachability::divergence::observe_row_coordinate_divergence` on the
// production `cfg(unix)` health-poll path (T4-B4) for a descriptive record.
// B6 remains the first slice allowed to compose any of it into a production
// verdict, so production verdicts are unchanged.
#[cfg(unix)]
pub(in crate::services::discord) mod reachability;
#[path = "health/rebind_request.rs"]
mod rebind_request;
mod recovery;
mod redaction;
mod relay_auto_heal;
// Await the existing periodic pass without spawning an unowned test task.
macro_rules! __upper_host_vis_55 {
    ($v0:vis) => {
#[cfg(any(test, feature = "test-support"))]
#[cfg(unix)]
$v0 async fn run_orphan_token_auto_heal_pass_for_tests(
    registry: &HealthRegistry,
    provider: &ProviderKind,
    runtimes: &[Arc<SharedData>],
) -> usize {
    let tick = tick_mailboxes::TickMailboxes::enumerate(provider, runtimes.to_vec()).await;
    relay_auto_heal::run_orphan_token_auto_heal_pass(registry, provider, &tick).await
}
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_55!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_55!(pub(crate));
mod relay_dead_reattach;
mod relay_progress;
pub(crate) mod role_expected;
mod routine_process;
mod routine_reset;
#[cfg(not(feature = "test-support"))]
pub(crate) use super::queue_io::input_owner::closed::repair_cleared_row;
#[cfg(feature = "test-support")]
pub use super::queue_io::input_owner::closed::repair_cleared_row;
pub(crate) use routine_process::cancel_routine_process_turn;
mod channel_home_seed;
mod runtime_resolve;
pub(crate) use channel_home_seed::inspect_at_boot as inspect_channel_home_seed_at_boot;
mod session_enrichment;
mod snapshot;
mod stall_liveness;
mod stall_verdict;
pub(in crate::services::discord) mod tail_evidence;
macro_rules! __upper_host_vis_79 {
    ($v0:vis) => {
#[cfg(any(test, feature = "test-support"))]
$v0 mod test_support;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_79!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_79!(pub(crate));
#[path = "health/recovery/tick_mailboxes.rs"]
mod tick_mailboxes;
pub(in crate::services::discord) use tail_evidence::TailObservation;
// #5188 (R5/R6): a delivery binding pointed at a transcript Claude abandoned.
mod tmux_preflight;
mod transcript_binding_stall;
#[cfg(any(test, feature = "test-support"))]
#[cfg(not(feature = "test-support"))]
pub(in crate::services::discord) use recovery::run_stall_watchdog_pass;
#[cfg(any(test, feature = "test-support"))]
#[cfg(feature = "test-support")]
pub use recovery::run_stall_watchdog_pass;
pub(crate) use tmux_preflight::attach_tmux_probe_preflight;
pub(crate) use tmux_preflight::spawn as spawn_tmux_probe_preflight;
pub(in crate::services::discord) use transcript_binding_stall::o_owns;
#[cfg(any(test, feature = "test-support"))]
#[cfg(not(feature = "test-support"))]
pub(in crate::services::discord) use transcript_binding_stall::o_witness_backdate_for_tests;
#[cfg(any(test, feature = "test-support"))]
#[cfg(feature = "test-support")]
pub use transcript_binding_stall::o_witness_backdate_for_tests;
mod thread_turn;
pub(crate) use thread_turn::ThreadTurnRuntime;
pub(in crate::services) mod turn_deliver;
mod unbound_owners;
mod unpaired_active_token;
pub(in crate::services::discord) use super::shared_state::health_ports::UnboundRuntimeSnapshot;
macro_rules! __upper_host_vis_99 {
    ($v0:vis) => {
$v0 mod watcher_respawn;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_99!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_99!(pub(in crate::services::discord));
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(not(feature = "test-support"))]
pub(in crate::services::discord) use watcher_respawn::lock_watcher_absence_for_test;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(feature = "test-support")]
pub use watcher_respawn::lock_watcher_absence_for_test;
pub(in crate::services::discord) use watcher_respawn::reclaim_watcherless_session_bound_relay;

// Keep the reservation type re-exported for the reserve/start API surface.
#[cfg(all(test, unix))]
pub(crate) use super::turn_presence::activity::tests::{
    BindingRoot, ReadyPane, bind_turn_mode_transcript, settled_reason,
};
mod presence_unknown;
#[cfg(unix)]
#[cfg(not(feature = "test-support"))]
pub(crate) use super::turn_presence::supervisor::observe_operator_notice;
#[cfg(unix)]
#[cfg(feature = "test-support")]
pub use super::turn_presence::supervisor::observe_operator_notice;
pub(crate) use super::turn_presence::supervisor::status as turn_presence_status;
#[cfg(all(test, unix))]
pub(crate) use super::turn_presence::supervisor::tests::seed_long_unknown_for_tests;
#[cfg(test)]
pub(crate) use super::turn_presence::supervisor::tests::seed_presence_for_tests;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(not(feature = "test-support"))]
pub(crate) use super::turn_presence::supervisor::restart_operator_notice_for_test;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(feature = "test-support")]
pub use super::turn_presence::supervisor::restart_operator_notice_for_test;
#[cfg(all(test, unix))]
pub(crate) use super::turn_presence::supervisor::send_operator_notices_on_this_thread;
#[cfg(any(test, feature = "test-support"))]
pub use crate::domain::human_input::ExternalHold;
#[cfg(test)]
pub use crate::domain::human_input::HumanInputDelivery;
#[cfg(any(test, feature = "test-support"))]
pub use crate::domain::human_input::HumanInputError;
pub(crate) use crate::services::discord::outbound::send_api::{handle_send, handle_senddm};
use crate::services::discord::outbound::send_gate::dm_default_agent_authorizes_unmapped_private_channel;
#[allow(unused_imports)]
pub use crate::services::discord::outbound::send_gate::is_allowed_send_source_for;
pub(crate) use crate::services::discord::outbound::send_gate::{
    ManualOutboundOptions, send_message_with_backends,
    send_message_with_backends_and_delivery_options,
};
#[allow(unused_imports)]
pub use headless_turn::HeadlessAgentTurnReservation;
pub use headless_turn::{
    reserve_headless_agent_turn, reserve_headless_agent_turn_in_dm, start_headless_agent_turn,
    start_headless_agent_turn_in_dm, start_reserved_headless_agent_turn_in_dm,
    start_reserved_headless_agent_turn_with_owner_channel,
};
pub use mailbox::purge_idle_channel_mailbox_registry_entry;
pub(crate) use presence_unknown::attach_turn_presence_unknown;
pub(crate) use transcript_binding_stall::attach_o_stall_reasons;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(not(feature = "test-support"))]
pub(crate) use transcript_binding_stall::o_verdict_for_tests;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(feature = "test-support")]
pub use transcript_binding_stall::o_verdict_for_tests;
pub(in crate::services::discord) use turn_deliver::CodexLedger;
pub(crate) use turn_deliver::decision_target;
#[cfg(any(test, feature = "test-support"))]
#[cfg(unix)]
#[cfg(not(feature = "test-support"))]
pub(crate) use turn_deliver::inject::first_input::v2_cold_bootstrap;
#[cfg(any(test, feature = "test-support"))]
#[cfg(unix)]
#[cfg(feature = "test-support")]
pub use turn_deliver::inject::first_input::v2_cold_bootstrap;
#[cfg(any(test, feature = "test-support"))]
#[cfg(unix)]
#[cfg(not(feature = "test-support"))]
pub(crate) use turn_deliver::inject::queued_owner::v2_effect;
#[cfg(any(test, feature = "test-support"))]
#[cfg(unix)]
#[cfg(feature = "test-support")]
pub use turn_deliver::inject::queued_owner::v2_effect;
#[cfg(any(test, feature = "test-support"))]
#[cfg(unix)]
#[cfg(not(feature = "test-support"))]
pub(crate) use turn_deliver::inject::queued_reconcile::v2_settle_exact;
#[cfg(any(test, feature = "test-support"))]
#[cfg(unix)]
#[cfg(feature = "test-support")]
pub use turn_deliver::inject::queued_reconcile::v2_settle_exact;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(not(feature = "test-support"))]
pub(crate) use turn_deliver::inject_tests::InjectPane;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(feature = "test-support")]
pub use turn_deliver::inject_tests::InjectPane;
#[cfg(all(test, unix))]
pub(crate) use turn_deliver::inject_tests::claim_kinded;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(not(feature = "test-support"))]
pub(crate) use turn_deliver::inject_tests::end_turn;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(feature = "test-support")]
pub use turn_deliver::inject_tests::end_turn;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(not(feature = "test-support"))]
pub(crate) use turn_deliver::inject_tests::inject_hook;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(feature = "test-support")]
pub use turn_deliver::inject_tests::inject_hook;
#[cfg(all(test, unix))]
pub(crate) use turn_deliver::inject_tests::queue_texts;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(not(feature = "test-support"))]
pub(crate) use turn_deliver::inject_tests::register_inject_runtime;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(feature = "test-support")]
pub use turn_deliver::inject_tests::register_inject_runtime;
#[cfg(all(test, unix))]
pub(crate) use turn_deliver::inject_tests::register_inject_runtime_for_provider;
#[cfg(all(test, unix))]
pub(crate) use turn_deliver::inject_tests::send_meanwhile;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(not(feature = "test-support"))]
pub(crate) use turn_deliver::inject_tests::start_without_gateway;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(feature = "test-support")]
pub use turn_deliver::inject_tests::start_without_gateway;
pub use turn_deliver::{HumanInputRequest, deliver_human_input, external_turn_hold_for_start};
pub(crate) use turn_deliver::InjectAttempt;
#[cfg(not(feature = "test-support"))]
pub(crate) use turn_deliver::InjectOrigin;
#[cfg(feature = "test-support")]
pub use turn_deliver::InjectOrigin;
pub(crate) use turn_deliver::SOURCE_OWNED;
pub(crate) use turn_deliver::inject_human_input;
pub(crate) use turn_deliver::{deliver_with_reply, preflight_human_input};
#[cfg(test)]
pub(crate) use turn_deliver::inflight_rows_for_tests;
#[cfg(any(test, feature = "test-support"))]
#[cfg(not(feature = "test-support"))]
pub(crate) use turn_deliver::register_bot_auth_for_tests;
#[cfg(any(test, feature = "test-support"))]
#[cfg(feature = "test-support")]
pub use turn_deliver::register_bot_auth_for_tests;
#[cfg(test)]
pub(crate) use turn_deliver::seed_external_turn_row_for_tests;
#[cfg(any(test, feature = "test-support"))]
#[cfg(not(feature = "test-support"))]
pub(crate) use turn_deliver::set_human_input_auth_for_tests;
#[cfg(any(test, feature = "test-support"))]
#[cfg(feature = "test-support")]
pub use turn_deliver::set_human_input_auth_for_tests;
// #5147: re-exported as a module (not as loose constants) so a consumer reads
// `self_watchdog::TCP_TIMEOUT` — a name that says which timeout — rather than a
// bare `TCP_TIMEOUT` at the health root.
#[cfg(test)]
pub(crate) use recovery::STALL_WATCHDOG_INTERVAL_SECS;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(not(feature = "test-support"))]
pub(crate) use recovery::StaleSweepWarrantFixture;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(feature = "test-support")]
pub use recovery::StaleSweepWarrantFixture;
#[cfg(test)]
pub(crate) use recovery::TOKEN_SUPERSEDED_PATH;
#[allow(unused_imports)]
pub(crate) use recovery::self_watchdog;
#[cfg(any(test, feature = "test-support"))]
#[cfg(not(feature = "test-support"))]
pub(crate) use recovery::stop_provider_channel_runtime_with_policy;
#[cfg(any(test, feature = "test-support"))]
#[cfg(feature = "test-support")]
pub use recovery::stop_provider_channel_runtime_with_policy;
#[allow(unused_imports)]
pub use recovery::{
    HardStopRuntimeResult, IdleTmuxStaleTurnRepairResult, PendingQueueSnapshot,
    PostCancelDrainOutcome, ProviderMailboxState, RuntimeTurnStopResult,
    clear_idle_tmux_stale_turn, clear_provider_channel_runtime,
    finish_cancelled_provider_channel_mailbox, force_kill_provider_channel_runtime,
    handle_rebind_inflight, handle_relay_recovery, provider_channel_mailbox_state,
    resolve_tmux_session_for_cancel, schedule_pending_queue_drain_after_cancel,
    snapshot_pending_queue_state, spawn_stall_watchdog, spawn_watchdog,
    stop_providerless_runtime_turn_preserving_watcher_strict_ownership,
    stop_runtime_turn_preserving_watcher,
};
pub(crate) use recovery::channel_has_active_turn;
pub(crate) use recovery::clear_resume_runtime_owner_after_death;
#[cfg(not(feature = "test-support"))]
pub(crate) use recovery::rebind_channel_provider_session;
#[cfg(feature = "test-support")]
pub use recovery::rebind_channel_provider_session;
pub(crate) use recovery::release_zombie_foreground_turn_by_tmux_name;
pub(crate) use recovery::resume_runtime_for_channel;
pub(crate) use recovery::retain_resume_runtime_owner_before_teardown;
#[cfg(not(feature = "test-support"))]
pub(crate) use recovery::stop_channel_runtime;
#[cfg(feature = "test-support")]
pub use recovery::stop_channel_runtime;
#[cfg(not(feature = "test-support"))]
pub(crate) use recovery::judge_provider_channel_stop;
#[cfg(feature = "test-support")]
pub use recovery::judge_provider_channel_stop;
#[cfg(not(feature = "test-support"))]
pub(crate) use recovery::stop_judged_provider_channel;
#[cfg(feature = "test-support")]
pub use recovery::stop_judged_provider_channel;
#[cfg(any(test, feature = "test-support"))]
#[cfg(not(feature = "test-support"))]
pub(crate) use runtime_resolve::owner_runtime_for_tests;
#[cfg(any(test, feature = "test-support"))]
#[cfg(feature = "test-support")]
pub use runtime_resolve::owner_runtime_for_tests;
macro_rules! __upper_host_vis_196 {
    ($v0:vis) => {
$v0 mod routine_ports;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_196!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_196!(pub(crate));
pub use runtime_resolve::resolve_bot_http;
use runtime_resolve::{resolve_direct_channel_runtime, resolve_direct_channel_shared};
#[cfg(not(feature = "test-support"))]
pub(crate) use runtime_resolve::resolve_intake_worker_runtime;
#[cfg(feature = "test-support")]
pub use runtime_resolve::resolve_intake_worker_runtime;
pub(crate) use runtime_resolve::resolve_utility_bot_http;
#[allow(unused_imports)]
pub use snapshot::{
    DiscordHealthSnapshot, HealthStatus, WatcherStateSnapshot, build_health_snapshot,
    build_public_health_snapshot,
};

/// Per-provider snapshot for the health response.
#[derive(Clone)]
pub(super) struct ProviderEntry {
    pub(super) name: String,
    pub(super) shared: Arc<SharedData>,
    pub(super) role: ProviderRuntimeRole,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ProviderRuntimeRole {
    Gateway,
    Standby,
    Worker,
}

impl ProviderRuntimeRole {
    pub(super) fn requires_gateway_connection(self) -> bool {
        matches!(self, Self::Gateway)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BotTokenReloadStatus {
    Reloaded,
    MissingOrInvalid,
    RuntimeRootUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BotTokenReloadScopeStatus {
    ReloadSupported,
    RestartRequired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BotTokenReloadScope {
    pub scope: &'static str,
    pub status: BotTokenReloadScopeStatus,
    pub live_reload_supported: bool,
    pub restart_required: bool,
    pub token_source: &'static str,
    pub detail: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BotTokenReloadScopes {
    pub utility_rest_clients: BotTokenReloadScope,
    pub provider_runtime_cached_token: BotTokenReloadScope,
    pub provider_gateway_session: BotTokenReloadScope,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BotTokenReloadEntry {
    pub bot: &'static str,
    pub credential: &'static str,
    pub status: BotTokenReloadStatus,
    pub reloaded: bool,
    pub previous_client_kept: bool,
    pub user_id_cache_invalidated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BotTokenReloadReport {
    pub announce: BotTokenReloadEntry,
    pub notify: BotTokenReloadEntry,
    pub runtime_root_available: bool,
    pub any_reloaded: bool,
    pub utility_bot_user_ids_invalidated: bool,
    pub scopes: BotTokenReloadScopes,
    pub provider_cached_bot_token_scope: &'static str,
}

pub fn bot_token_reload_scopes() -> BotTokenReloadScopes {
    BotTokenReloadScopes {
        utility_rest_clients: BotTokenReloadScope {
            scope: "utility_rest_clients",
            status: BotTokenReloadScopeStatus::ReloadSupported,
            live_reload_supported: true,
            restart_required: false,
            token_source: "credential/announce_bot_token and credential/notify_bot_token",
            detail: "POST /api/discord/bot-tokens/reload rebuilds announce/notify HealthRegistry REST clients in place.",
        },
        provider_runtime_cached_token: BotTokenReloadScope {
            scope: "provider_runtime_cached_token",
            status: BotTokenReloadScopeStatus::RestartRequired,
            live_reload_supported: false,
            restart_required: true,
            token_source: "discord.bots.<name>.token or credential/<name>_bot_token selected at provider runtime startup",
            detail: "SharedData.cached_bot_token is a OnceCell per provider runtime, so rotated provider REST fallback credentials are not adopted until dcserver restarts.",
        },
        provider_gateway_session: BotTokenReloadScope {
            scope: "provider_gateway_session",
            status: BotTokenReloadScopeStatus::RestartRequired,
            live_reload_supported: false,
            restart_required: true,
            token_source: "discord.bots.<name>.token or credential/<name>_bot_token selected at provider runtime startup",
            detail: "Discord gateway sessions are created by provider runtimes at startup; reconnecting them with a rotated token requires a dcserver restart.",
        },
    }
}

/// Boot-relative age at which a provider's unfinished reconcile stops being
/// reported as in-progress and is promoted to a named stalled diagnosis (#5449).
/// The promotion does not release the deploy block — it only bounds how long the
/// block stays anonymous.
///
/// Also reused as the startup-doctor rearm window
/// (`STARTUP_DOCTOR_REARM_WINDOW`). #5071 S0 r2 F4: that sharing is NOT an
/// exclusivity proof, and an earlier version of this doc claimed one. The two
/// clocks have different origins — this age runs from the provider's
/// `RestartLifecycle::recovery_started_at`, stamped when its `SharedData` is
/// built and therefore already ticking before it registers, while the rearm
/// window runs from the barrier's release — so a provider whose reconcile is
/// already old can register into a still-open rearm window and be reported as
/// stalled while that window runs.
///
/// The rearm does NOT keep every boot from pairing a `reconcile_stalled`
/// reason with a stale no-provider skip (#5071 S0 r3/r4 review):
///   • the rearm poll replaces the skip when a poll observes a registration
///     while the window is still open — `startup_doctor_rearm_due` checks
///     expiry before the generation, so a registration that no poll observes
///     before expiry (including one landing inside the final poll interval)
///     is given up;
///   • if none ever registers, `provider_probe` has no registered provider to
///     attribute a `provider:<name>:reconcile_stalled` reason to — an empty
///     registry reports `no_providers_registered` instead;
///   • once the window is given up the stale skip persists for the rest of
///     the boot beside that provider's reasons; deploys are then guarded in
///     `_defaults.sh` by `_health_json_names_a_provider_runtime`, which
///     refuses the no-provider rescue when the health body names a provider
///     runtime, and by the `reconcile_stalled` deny, which rejects such a
///     body independently of any skip.
pub(in crate::services::discord) const RECONCILE_STALL_AFTER: std::time::Duration =
    std::time::Duration::from_secs(180);

/// Whether this boot's startup doctor found an empty provider registry when the
/// reconcile barrier released. Single writer: the startup-doctor skip branch.
/// Read by the reconcile-stall WARN, which cannot reach the registry from a
/// per-provider probe, so that a stalled reconcile which also lost its startup
/// diagnostic is distinguishable from one that did not (#5449).
static STARTUP_DOCTOR_SAW_EMPTY_REGISTRY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(in crate::services::discord) fn note_startup_doctor_saw_empty_registry() {
    STARTUP_DOCTOR_SAW_EMPTY_REGISTRY.store(true, Ordering::Release);
}

pub(in crate::services::discord) fn startup_doctor_saw_empty_registry() -> bool {
    STARTUP_DOCTOR_SAW_EMPTY_REGISTRY.load(Ordering::Acquire)
}

/// Registry that providers register with so the unified axum API can query all of them.
/// Also holds Discord HTTP clients for agent-to-agent message routing.
pub struct HealthRegistry {
    channel_home_seed_issues: tokio::sync::Mutex<Vec<channel_home_seed::Issue>>,
    providers: tokio::sync::Mutex<Vec<ProviderEntry>>,
    /// Monotonic count of accepted provider registrations. `providers` has no
    /// notify/watch channel and every one of its observers is a pull-mode
    /// reader, so the startup doctor polls this counter to notice a
    /// registration that landed after it had already decided there was nothing
    /// to diagnose (#5449). Duplicate-ignored registrations do not advance it.
    registrations: AtomicU64,
    started_at: Instant,
    /// Wall-clock (Unix seconds) at which this dcserver process booted.
    /// `started_at` is a monotonic `Instant` and cannot be compared against
    /// the Unix timestamps parsed from inflight `updated_at` strings, so the
    /// stall watchdog uses this field to grant a post-restart grace window:
    /// an inflight row that went stale *before* the restart must not be
    /// force-cleaned until the watcher has had a full staleness window after
    /// boot to re-sync (#3041).
    started_at_unix: i64,
    /// Discord HTTP clients keyed by provider name (for sending messages via correct bot)
    discord_http: tokio::sync::Mutex<Vec<(String, Arc<serenity::Http>)>>,
    /// HTTP clients and identity caches keyed by stable utility-bot role.
    utility_bots: [UtilityBotRuntime; UtilityBotRole::ALL.len()],
}

struct UtilityBotRuntime {
    role: UtilityBotRole,
    http: tokio::sync::Mutex<Option<Arc<serenity::Http>>>,
    user_id: tokio::sync::Mutex<Option<(u64, u64)>>,
    token_generation: AtomicU64,
}

impl UtilityBotRuntime {
    fn new(role: UtilityBotRole) -> Self {
        Self {
            role,
            http: tokio::sync::Mutex::new(None),
            user_id: tokio::sync::Mutex::new(None),
            token_generation: AtomicU64::new(0),
        }
    }
}

/// Result of resolving one utility bot's Discord user id.
///
/// `Unconfigured` is a stable absence: there is no HTTP client for that bot, so
/// catch-up does not need to wait for an identity that this runtime cannot
/// produce. `Unavailable` is deliberately distinct: a configured/current HTTP
/// client exists, but Discord could not resolve its user id (or token rotation
/// kept changing underneath the lookup). Callers that would make an irreversible
/// sender-identity decision must defer rather than treating that transient miss
/// as "not this utility bot".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UtilityBotUserIdResolution {
    Resolved(u64),
    Unconfigured,
    Unavailable,
}

impl UtilityBotUserIdResolution {
    pub(crate) fn user_id(self) -> Option<u64> {
        match self {
            Self::Resolved(user_id) => Some(user_id),
            Self::Unconfigured | Self::Unavailable => None,
        }
    }
}

macro_rules! __upper_host_vis_431 {
    ($v0:vis) => {
#[cfg(any(test, feature = "test-support"))]
    $v0 fn age_for_tests(&mut self, seconds: i64) {
        self.started_at_unix = chrono::Utc::now().timestamp() - seconds;
    }
    };
}

macro_rules! __upper_host_vis_475 {
    ($v0:vis) => {
#[cfg(any(test, feature = "test-support"))]
    $v0 async fn set_utility_bot_http_for_tests(
        &self,
        role: UtilityBotRole,
        http: Arc<serenity::Http>,
    ) {
        *self.utility_bot(role).http.lock().await = Some(http);
    }
    };
}

macro_rules! __upper_host_vis_503 {
    ($v0:vis) => {
$v0 async fn register_worker(&self, name: String, shared: Arc<SharedData>) {
        self.register_with_role(name, shared, ProviderRuntimeRole::Worker)
            .await;
    }
    };
}

macro_rules! __upper_host_vis_525 {
    ($v0:vis) => {
$v0 async fn register(&self, name: String, shared: Arc<SharedData>) {
        self.register_with_role(name, shared, ProviderRuntimeRole::Gateway)
            .await;
    }
    };
}

macro_rules! __upper_host_vis_699 {
    ($v0:vis) => {
$v0 async fn register_http(&self, provider: String, http: Arc<serenity::Http>) {
        self.discord_http.lock().await.push((provider, http));
    }
    };
}

impl HealthRegistry {
    #[cfg(feature = "test-support")]
    __upper_host_vis_431!(pub);
    #[cfg(not(feature = "test-support"))]
    __upper_host_vis_431!(pub(in crate::services::discord));
    pub fn new() -> Self {
        runtime_registry::install_owner_actor();
        // A live registry implies the observer hook, so every registry install path publishes.
        super::tui_prompt_relay::install_observer_publication();
        // Recorded Herdr turn starts reach their durable rows through this writer.
        super::inflight::install_turn_start_sink();
        // Runtime readers below Discord reach custody and the strict journal through these hooks.
        super::terminal_delivery_custody::install_runtime_reads();
        #[cfg(unix)]
        super::session_relay_sink::journal::install_exact_append();
        Self {
            channel_home_seed_issues: tokio::sync::Mutex::new(Vec::new()),
            providers: tokio::sync::Mutex::new(Vec::new()),
            registrations: AtomicU64::new(0),
            started_at: Instant::now(),
            started_at_unix: chrono::Utc::now().timestamp(),
            discord_http: tokio::sync::Mutex::new(Vec::new()),
            utility_bots: UtilityBotRole::ALL.map(UtilityBotRuntime::new),
        }
    }

    /// Wall-clock Unix seconds at which this dcserver process booted. Used by
    /// the stall watchdog to anchor its post-restart grace window (#3041).
    pub(crate) fn started_at_unix(&self) -> i64 {
        self.started_at_unix
    }

    fn utility_bot(&self, role: UtilityBotRole) -> &UtilityBotRuntime {
        &self.utility_bots[role as usize]
    }

    /// Snapshot one utility-bot HTTP client by semantic role.
    pub(crate) async fn utility_bot_http_clone(
        &self,
        role: UtilityBotRole,
    ) -> Option<Arc<serenity::Http>> {
        self.utility_bot(role).http.lock().await.clone()
    }

    /// Test-only: installs a utility-bot client pointed at a mock Discord.
    #[cfg(feature = "test-support")]
    __upper_host_vis_475!(pub);
    #[cfg(not(feature = "test-support"))]
    __upper_host_vis_475!(pub(crate));

    /// Test-only: resolves a utility bot to `id` for its current token without a Discord lookup.
    #[cfg(test)]
    pub(crate) async fn set_utility_bot_user_id_for_tests(&self, role: UtilityBotRole, id: u64) {
        let runtime = self.utility_bot(role);
        let generation = runtime.token_generation.load(Ordering::SeqCst);
        *runtime.user_id.lock().await = Some((id, generation));
    }

    /// Snapshot the announce-role HTTP client. This role is where `Manage
    /// Messages` permissions are concentrated, so pin/unpin lifecycle code
    /// prefers it over per-provider HTTP clients.
    pub(crate) async fn announce_http_clone(&self) -> Option<Arc<serenity::Http>> {
        self.utility_bot_http_clone(UtilityBotRole::Announce).await
    }

    pub(crate) async fn register_standby(&self, name: String, shared: Arc<SharedData>) {
        self.register_with_role(name, shared, ProviderRuntimeRole::Standby)
            .await;
    }

    #[cfg(feature = "test-support")]
    __upper_host_vis_503!(pub);
    #[cfg(not(feature = "test-support"))]
    __upper_host_vis_503!(pub(crate));

    pub(crate) async fn all_providers_are_standby(&self) -> bool {
        let providers = self.providers.lock().await;
        !providers.is_empty()
            && providers
                .iter()
                .all(|entry| entry.role == ProviderRuntimeRole::Standby)
    }

    pub(in crate::services::discord) async fn provider_runtimes(&self) -> Vec<Arc<SharedData>> {
        self.providers
            .lock()
            .await
            .iter()
            .map(|entry| entry.shared.clone())
            .collect()
    }

    #[cfg(feature = "test-support")]
    __upper_host_vis_525!(pub);
    #[cfg(not(feature = "test-support"))]
    __upper_host_vis_525!(pub(crate));

    async fn register_with_role(
        &self,
        name: String,
        shared: Arc<SharedData>,
        role: ProviderRuntimeRole,
    ) {
        let mut providers = self.providers.lock().await;
        if providers
            .iter()
            .any(|entry| std::sync::Arc::ptr_eq(&entry.shared, &shared))
        {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!(
                "  [{ts}] ⚠ duplicate health runtime registration ignored: {}",
                name
            );
            return;
        }
        if providers.iter().any(|entry| entry.name == name) {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] 🩺 registering additional health runtime for provider: {}",
                name
            );
        }
        providers.push(ProviderEntry { name, shared, role });
        // Bumped under the `providers` lock and after the push, so a reader that
        // observes a new generation and then takes the lock sees the entry.
        self.registrations.fetch_add(1, Ordering::AcqRel);
    }

    pub(in crate::services::discord) async fn dm_default_agent_authorizes_private_channel(
        &self,
        channel_id: ChannelId,
        is_private_channel: bool,
        source: &str,
    ) -> bool {
        if !is_private_channel {
            return false;
        }

        let shared_runtimes: Vec<Arc<SharedData>> = self
            .providers
            .lock()
            .await
            .iter()
            .map(|entry| entry.shared.clone())
            .collect();

        for shared in shared_runtimes {
            let provider = { shared.settings.read().await.provider.clone() };
            let session_bound = {
                let data = shared.core.lock().await;
                data.sessions.contains_key(&channel_id)
            };
            if dm_default_agent_authorizes_unmapped_private_channel(
                is_private_channel,
                source,
                &provider,
                session_bound,
            ) {
                return true;
            }
        }

        false
    }

    /// Owned view of the registered providers, with the mutex RELEASED before
    /// the caller probes them (#5736).
    ///
    /// The health builds walk every mailbox of every provider with file IO and a
    /// tmux probe per channel. Doing that under `providers` serialized the poll
    /// against every path that takes the same lock — registration, the recovery
    /// sweeps, and the runtime resolvers — so one slow probe delayed real
    /// recovery work rather than just the response. Cloning is an `Arc` bump and
    /// a `String` per provider; the registry list is a handful of entries.
    ///
    /// The cost is that a provider registered or removed mid-build is not
    /// observed by that build; a health snapshot is a sample, not a transaction.
    pub(super) async fn provider_entries_snapshot(&self) -> Vec<ProviderEntry> {
        self.providers.lock().await.clone()
    }

    pub(super) async fn registered_provider_count(&self) -> usize {
        self.providers.lock().await.len()
    }

    /// Snapshot of the accepted-registration counter. Lock-free on purpose: the
    /// startup-doctor rearm poll must not contend with a provider that is trying
    /// to register (#5449).
    pub(super) fn registration_generation(&self) -> u64 {
        self.registrations.load(Ordering::Acquire)
    }

    pub(in crate::services::discord) async fn shared_for_provider(
        &self,
        provider: &ProviderKind,
    ) -> Option<Arc<SharedData>> {
        self.providers
            .lock()
            .await
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(provider.as_str()))
            .map(|entry| entry.shared.clone())
    }

    /// Channel-aware variant of [`Self::shared_for_provider`].
    ///
    /// Once `register` stopped deduping by provider name (multi-bot
    /// deployments register several runtimes under the same provider),
    /// the name-only lookup above resolves whichever runtime registered
    /// first. Recovery/relay paths that are scoped to a single channel
    /// would then stop, drain, or relay against the *wrong* runtime's
    /// mailbox/inflight for that channel — the turn looks cut off and
    /// progress stops updating for the other bot.
    ///
    /// This disambiguates by the runtime's allowed/live channel set via
    /// the same selection logic `resolve_direct_channel_shared` uses. For
    /// a single registered runtime it returns that runtime regardless of
    /// channel, so single-bot deployments behave exactly as before.
    pub(crate) async fn shared_for_provider_on_channel(
        &self,
        provider: &ProviderKind,
        channel_id: ChannelId,
    ) -> Option<Arc<SharedData>> {
        resolve_direct_channel_shared(self, channel_id, provider)
            .await
            .ok()
    }

    /// Every runtime registered under `provider`'s name.
    ///
    /// `shared_for_provider` returns only the first-registered runtime,
    /// which is correct for channel-scoped lookups (paired with
    /// `shared_for_provider_on_channel`) but wrong for provider-global
    /// sweeps like the stall watchdog: in a multi-bot deployment the
    /// later-registered runtime's channels would never be visited, so its
    /// stalled turns would never be force-cleaned (turn looks cut off,
    /// progress stops updating). Callers that must touch every runtime use
    /// this and then resolve the owning runtime per channel.
    pub(in crate::services::discord) async fn all_shared_for_provider(
        &self,
        provider: &ProviderKind,
    ) -> Vec<Arc<SharedData>> {
        self.providers
            .lock()
            .await
            .iter()
            .filter(|entry| entry.name.eq_ignore_ascii_case(provider.as_str()))
            .map(|entry| entry.shared.clone())
            .collect()
    }

    /// Bot token hashes of the runtimes registered under `provider`, sorted and deduplicated.
    pub(crate) async fn registered_token_hashes(&self, provider: &ProviderKind) -> Vec<String> {
        let mut hashes: Vec<String> = self
            .providers
            .lock()
            .await
            .iter()
            .filter(|entry| entry.name.eq_ignore_ascii_case(provider.as_str()))
            .map(|entry| entry.shared.token_hash.clone())
            .collect();
        hashes.sort();
        hashes.dedup();
        hashes
    }

    #[cfg(feature = "test-support")]
    __upper_host_vis_699!(pub);
    #[cfg(not(feature = "test-support"))]
    __upper_host_vis_699!(pub(super));

    /// #896: Rebind a live tmux session to a freshly-created inflight state
    /// for the given provider/channel, routing through the provider's
    /// registered `SharedData` and Discord HTTP. Returns `None` when the
    /// provider is not registered with this dcserver (standalone mode or
    /// cross-runtime target); the HTTP handler maps that to 503. The inner
    /// `Result` carries typed failures from `rebind_inflight_for_channel`
    /// so the handler can pick the right HTTP status.
    ///
    /// Kept on the registry (rather than exposing `SharedData` directly via
    /// an accessor) so this crate does not leak the `pub(in crate::services)`
    /// `SharedData` type across the service boundary.
    pub(in crate::services::discord) async fn rebind_inflight(
        &self,
        provider: &crate::services::provider::ProviderKind,
        channel_id: u64,
        tmux_override: Option<String>,
        overrides: super::recovery_engine::ManualRebindOverrides,
        expected_episode: Option<&super::inflight::InflightEpisodePin>,
    ) -> Option<Result<super::recovery_engine::RebindOutcome, super::recovery_engine::RebindError>>
    {
        // Channel-aware: multi-bot deployments register several runtimes
        // under one provider name, so a first-match-by-name lookup would
        // rebind whichever runtime registered first instead of the one
        // that actually owns `channel_id`, leaving the real runtime's
        // orphan inflight untouched (turn stuck, no progress). This reuses
        // the same selection logic as the direct channel resolver and
        // falls back to the single registered runtime when only one
        // exists, so single-bot behaviour is unchanged.
        let (http, shared) =
            resolve_direct_channel_runtime(self, ChannelId::new(channel_id), provider)
                .await
                .ok()?;
        Some(
            super::recovery_engine::rebind_inflight_for_channel(
                &http,
                &shared,
                provider,
                channel_id,
                tmux_override,
                overrides,
                expected_episode,
            )
            .await,
        )
    }

    /// `expected_episode` pins the inflight row the absence sweep observed, so
    /// the rebind adopts that row instead of clearing and re-minting it.
    pub(in crate::services::discord) async fn rebind_inflight_after_force_clean(
        &self,
        provider: &crate::services::provider::ProviderKind,
        channel_id: u64,
        tmux_override: Option<String>,
        minimum_initial_offset: Option<u64>,
        expected_episode: Option<&super::inflight::InflightEpisodePin>,
    ) -> Option<Result<super::recovery_engine::RebindOutcome, super::recovery_engine::RebindError>>
    {
        let (http, shared) =
            resolve_direct_channel_runtime(self, ChannelId::new(channel_id), provider)
                .await
                .ok()?;
        Some(
            super::recovery_engine::rebind_inflight_for_channel_with_minimum_start_offset(
                &http,
                &shared,
                provider,
                channel_id,
                tmux_override,
                minimum_initial_offset,
                expected_episode,
            )
            .await,
        )
    }

    /// Load announce + notify bot tokens from the canonical runtime credential path.
    /// Call once at startup before the axum server begins accepting requests.
    pub async fn init_bot_tokens(&self) {
        self.reload_bot_tokens_inner(false).await;
    }

    /// Issue #2047 Finding 11 — operator-triggered token rotation.
    ///
    /// Re-read the utility-bot credential files and rebuild the role-keyed
    /// `serenity::Http` clients in place. Clients are replaced atomically
    /// (per-mutex), and cached user ids are cleared so the next
    /// `utility_bot_user_id` call re-derives them against the new token.
    ///
    /// Returns a structured report so operator surfaces can distinguish
    /// "reloaded", "credential missing/invalid, kept prior client", and
    /// "runtime root unavailable" without ever exposing token material.
    pub async fn reload_bot_tokens(&self) -> BotTokenReloadReport {
        self.reload_bot_tokens_inner(true).await
    }

    async fn reload_bot_tokens_inner(&self, rotation: bool) -> BotTokenReloadReport {
        let runtime_root_available = super::runtime_store::agentdesk_root().is_some();
        let announce_runtime = self.utility_bot(UtilityBotRole::Announce);
        let notify_runtime = self.utility_bot(UtilityBotRole::Notify);
        let (announce, notify) = if runtime_root_available {
            (
                self.reload_utility_bot_token(announce_runtime, rotation)
                    .await,
                self.reload_utility_bot_token(notify_runtime, rotation)
                    .await,
            )
        } else {
            let announce = self
                .runtime_root_unavailable_reload_entry(announce_runtime)
                .await;
            let notify = self
                .runtime_root_unavailable_reload_entry(notify_runtime)
                .await;
            if rotation {
                tracing::warn!(
                    "reload_bot_tokens called before agentdesk runtime root is initialised"
                );
            }
            (announce, notify)
        };

        BotTokenReloadReport {
            runtime_root_available,
            any_reloaded: announce.reloaded || notify.reloaded,
            utility_bot_user_ids_invalidated: announce.user_id_cache_invalidated
                || notify.user_id_cache_invalidated,
            scopes: bot_token_reload_scopes(),
            provider_cached_bot_token_scope: "announce/notify HealthRegistry clients are reloaded; provider runtime SharedData.cached_bot_token is restart-only",
            announce,
            notify,
        }
    }

    async fn reload_utility_bot_token(
        &self,
        runtime: &UtilityBotRuntime,
        rotation: bool,
    ) -> BotTokenReloadEntry {
        let role = runtime.role;
        let bot_name = role.alias();
        let credential = role.credential_label();
        if let Some(token) = crate::credential::read_bot_token(bot_name) {
            let http = Arc::new(serenity::Http::new(&format!("Bot {token}")));
            *runtime.http.lock().await = Some(http);
            // Invalidate the cached user-id so the next utility call re-resolves
            // it via the rotated token; otherwise a stale id from a revoked bot
            // account could leak into routing.
            let mut user_id = runtime.user_id.lock().await;
            *user_id = None;
            runtime.token_generation.fetch_add(1, Ordering::SeqCst);
            let ts = chrono::Local::now().format("%H:%M:%S");
            let emoji = role.log_emoji();
            let action = if rotation { "reloaded" } else { "loaded" };
            tracing::info!(
                "  [{ts}] {emoji} {bot_name} bot {action} for /api/discord/send routing"
            );
            return BotTokenReloadEntry {
                bot: bot_name,
                credential,
                status: BotTokenReloadStatus::Reloaded,
                reloaded: true,
                previous_client_kept: false,
                user_id_cache_invalidated: true,
            };
        }

        let previous_client_kept = runtime.http.lock().await.is_some();
        if rotation {
            tracing::warn!(
                bot = bot_name,
                "reload_bot_tokens: credential file missing or invalid; keeping previous client"
            );
        }
        BotTokenReloadEntry {
            bot: bot_name,
            credential,
            status: BotTokenReloadStatus::MissingOrInvalid,
            reloaded: false,
            previous_client_kept,
            user_id_cache_invalidated: false,
        }
    }

    async fn runtime_root_unavailable_reload_entry(
        &self,
        runtime: &UtilityBotRuntime,
    ) -> BotTokenReloadEntry {
        BotTokenReloadEntry {
            bot: runtime.role.alias(),
            credential: runtime.role.credential_label(),
            status: BotTokenReloadStatus::RuntimeRootUnavailable,
            reloaded: false,
            previous_client_kept: runtime.http.lock().await.is_some(),
            user_id_cache_invalidated: false,
        }
    }

    pub async fn utility_bot_user_id(&self, role: UtilityBotRole) -> Option<u64> {
        self.utility_bot_user_id_resolution(role).await.user_id()
    }

    pub(crate) async fn utility_bot_user_id_resolution(
        &self,
        role: UtilityBotRole,
    ) -> UtilityBotUserIdResolution {
        let runtime = self.utility_bot(role);
        Self::utility_bot_user_id_resolution_from(
            &runtime.http,
            &runtime.user_id,
            &runtime.token_generation,
        )
        .await
    }

    async fn utility_bot_user_id_resolution_from(
        http_field: &tokio::sync::Mutex<Option<Arc<serenity::Http>>>,
        user_id_field: &tokio::sync::Mutex<Option<(u64, u64)>>,
        token_generation: &AtomicU64,
    ) -> UtilityBotUserIdResolution {
        for _ in 0..3 {
            let current_generation = token_generation.load(Ordering::SeqCst);
            if let Some((id, cached_generation)) = *user_id_field.lock().await
                && cached_generation == current_generation
            {
                return UtilityBotUserIdResolution::Resolved(id);
            }
            let Some(http) = http_field.lock().await.clone() else {
                return UtilityBotUserIdResolution::Unconfigured;
            };
            let observed_generation = token_generation.load(Ordering::SeqCst);
            let user = match http.get_current_user().await {
                Ok(user) => user,
                Err(_) => {
                    if Self::utility_bot_http_matches_current(http_field, &http).await {
                        return UtilityBotUserIdResolution::Unavailable;
                    }
                    continue;
                }
            };
            let id = user.id.get();
            if Self::cache_utility_bot_user_id_if_current(
                http_field,
                user_id_field,
                token_generation,
                observed_generation,
                &http,
                id,
            )
            .await
            {
                return UtilityBotUserIdResolution::Resolved(id);
            }
        }
        UtilityBotUserIdResolution::Unavailable
    }

    async fn utility_bot_http_matches_current(
        http_field: &tokio::sync::Mutex<Option<Arc<serenity::Http>>>,
        expected_http: &Arc<serenity::Http>,
    ) -> bool {
        http_field
            .lock()
            .await
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, expected_http))
    }

    async fn cache_utility_bot_user_id_if_current(
        http_field: &tokio::sync::Mutex<Option<Arc<serenity::Http>>>,
        user_id_field: &tokio::sync::Mutex<Option<(u64, u64)>>,
        token_generation: &AtomicU64,
        expected_generation: u64,
        expected_http: &Arc<serenity::Http>,
        id: u64,
    ) -> bool {
        if token_generation.load(Ordering::SeqCst) != expected_generation {
            return false;
        }
        if !Self::utility_bot_http_matches_current(http_field, expected_http).await {
            return false;
        }
        let mut cached_user_id = user_id_field.lock().await;
        if token_generation.load(Ordering::SeqCst) != expected_generation {
            return false;
        }
        if cached_user_id
            .as_ref()
            .is_none_or(|(_, cached_generation)| *cached_generation != expected_generation)
        {
            *cached_user_id = Some((id, expected_generation));
        }
        true
    }
}

#[cfg(test)]
#[path = "health/registry_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
pub(crate) use recovery::before_carried_archive_for_tests;
