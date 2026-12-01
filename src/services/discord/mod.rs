use crate::services::engine_runtime::EngineRuntime;
#[cfg(test)]
use adk_discord::services::discord::abandon_request_store;
use adk_discord::services::discord::adk_session;
macro_rules! __upper_host_vis_5 {
    ($v5_0:vis) => {
$v5_0 mod admin_host_guard;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_5!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_5!(pub(crate));
macro_rules! __upper_host_vis_6 {
    ($v6_0:vis) => {
$v6_0 mod agent_handoff;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_6!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_6!(pub(crate));
pub(crate) use adk_discord::services::discord::agentdesk_config;
use adk_discord::services::discord::answer_flush_barrier;
#[cfg(unix)]
pub(crate) use adk_discord::services::discord::herdr_terminate;
pub(crate) use adk_discord::services::discord::session_locator;
pub(crate) use adk_engine::services::discord::busy_followup_retry_store;
#[cfg(all(test, unix))]
pub(crate) mod session_locator_fixture_test_support;
// #3479 item-2: restart-gap message recovery extracted to its catch-up sibling.
macro_rules! __upper_host_vis_16 {
    ($v16_0:vis) => {
$v16_0 mod catch_up;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_16!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_16!();
pub(crate) use adk_runtime::services::discord::codex_absence;
macro_rules! __upper_host_vis_18 {
    ($v18_0:vis) => {
$v18_0 mod commands;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_18!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_18!();
#[cfg(test)]
use adk_discord::services::discord::compact_turn_authority;
#[cfg(unix)]
pub(crate) use commands::stop::run_herdr_agent_stop;
pub(crate) mod decision_forums;
pub(crate) mod decisions;
pub(crate) mod delegation_card;
use adk_discord::services::discord::delete_ownership;
use adk_discord::services::discord::delivery_lease_cell;
mod delivery_lease_key;
use adk_discord::services::discord::destructive_cancel_gate;
use adk_discord::services::discord::discord_io;
pub(crate) use adk_discord::services::discord::dispatch_policy;
pub(crate) mod e2e_control;
use adk_discord::services::discord::footer_retirement;
use adk_discord::services::discord::footer_view_reconciler;
pub(crate) use adk_discord::services::discord::formatting;
use adk_discord::services::discord::gateway;
pub use adk_discord::services::discord::gateway_tenure;
macro_rules! __upper_host_vis_38 {
    ($v38_0:vis) => {
$v38_0 mod health;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_38!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_38!(pub(crate));
pub(crate) use adk_discord::services::discord::host_defer_gate;
pub(crate) use adk_discord::services::discord::host_key_derivation;
pub(crate) use adk_discord::services::discord::host_liveness;
#[cfg(test)]
pub(crate) mod host_teardown_fixture_test_host;
pub(crate) use adk_discord::services::discord::host_teardown_gate;
pub(crate) use adk_discord::services::discord::http;
mod idle_detector;
use adk_discord::services::discord::idle_relay_drift;
use adk_discord::services::discord::inflight;
#[cfg(test)]
pub(crate) use inflight::read_only_owner_snapshot::save_actual_episode_for_tests;
pub(crate) use inflight::{install_codex_absence_reader, install_engine_probes};
mod inflight_heartbeat_sweeper;
use adk_discord::services::discord::mailbox_finish;
use adk_discord::services::discord::mailbox_probe;
pub(crate) use adk_engine::services::discord::inject_disposition;
pub(crate) use adk_engine::services::discord::internal_api;
mod mcp_credential_watcher;
mod model_catalog;
mod model_picker_interaction;
pub(crate) mod monitoring_status;
pub(crate) use adk_runtime::services::discord::org_schema;
#[cfg(test)]
pub(crate) mod org_writer;
pub(crate) use adk_discord::services::discord::outbound;
use adk_discord::services::discord::placeholder_cleanup;
use adk_discord::services::discord::placeholder_controller;
use adk_discord::services::discord::placeholder_live_events;
use adk_discord::services::discord::placeholder_sweeper;
pub(crate) use adk_discord::services::discord::prompt_builder;
use adk_discord::services::discord::queue_dispatch;
#[cfg(not(feature = "test-support"))]
pub(crate) use adk_discord::services::discord::queue_io;
#[cfg(feature = "test-support")]
pub use adk_discord::services::discord::queue_io;
use adk_discord::services::discord::queue_marker;
use adk_discord::services::discord::queue_reactions;
// #5191: catch-up recovery dedup identity set (queue + active + reservation).
use adk_discord::services::discord::queued_placeholders_store;
mod reaction_cleanup;
use adk_discord::services::discord::reaction_lifecycle;
use adk_discord::services::discord::readopted_mailbox_ledger;
use adk_discord::services::discord::relay_coord;
use adk_discord::services::discord::relay_health;
use adk_engine::services::discord::recovery_known_ids;
macro_rules! __upper_host_vis_82 {
    ($v82_0:vis) => {
$v82_0 mod relay_recovery;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_82!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_82!(pub(crate));
use adk_discord::services::discord::replace_outcome_policy;
pub(crate) use adk_runtime::services::discord::response_sanitizer;
// #3983 item4: one-shot top session banner emit + dual-path (sink/watcher) de-dup.
use adk_discord::services::discord::session_banner;
macro_rules! __upper_host_vis_88 {
    ($v88_0:vis) => {
#[cfg(unix)]
$v88_0 mod session_relay_sink;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_88!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_88!();
#[cfg(unix)]
pub(crate) use session_relay_sink::journal::append_exact_metadata;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub(crate) use session_relay_sink::journal::install_exact_append;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(not(feature = "test-support"))]
pub(crate) use session_relay_sink::journal::exact_duplicate_pg_full_fields_and_legacy_same_key_other_attempt;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(feature = "test-support")]
pub use session_relay_sink::journal::exact_duplicate_pg_full_fields_and_legacy_same_key_other_attempt;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(not(feature = "test-support"))]
pub(crate) use session_relay_sink::journal::exact_namespace_pg_old_reader_and_legacy_binding_bytes_unchanged;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(feature = "test-support")]
pub use session_relay_sink::journal::exact_namespace_pg_old_reader_and_legacy_binding_bytes_unchanged;
mod sidecar_interaction;
// #2011 Phase 5.3: standalone JSONL → Discord relay loop on cluster-standby nodes (leader uses tmux_watcher's relay path).
#[cfg(all(test, unix))]
use adk_discord::services::discord::standby_relay;
// #1074: landing zone for the future recovery-engine module split (restart / runtime / manual_rebind; see `docs/recovery-paths.md`). Named `recovery_paths` to avoid shadowing the `recovery_engine as recovery` alias until the split lands.
use adk_discord::services::discord::recovery_engine;
#[cfg(test)]
use adk_discord::services::discord::recovery_paths;
mod restart_mode;
// Scheduled-delivery isolation mark and outcome settlement for inflight turns.
use adk_discord::services::discord::scheduled_turn;
// Execution receipts of every row-removing ending, and settlement of rows kept marked.
use adk_discord::services::discord::receipt_settle;
#[cfg(test)]
pub(crate) use receipt_settle::settle_v2_drops;
// #1074: session identity parsing SSoT (legacy + namespaced session_key forms).
macro_rules! __upper_host_vis_114 {
    ($v114_0:vis) => {
$v114_0 mod restart_report;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_114!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_114!(pub(crate));
macro_rules! __upper_host_vis_115 {
    ($v115_0:vis) => {
$v115_0 mod router;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_115!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_115!();
macro_rules! __upper_host_vis_116 {
    ($v116_0:vis) => {
$v116_0 mod runtime_bootstrap;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_116!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_116!();
use adk_discord::services::discord::skills_scan;
#[cfg(not(feature = "test-support"))]
use adk_discord::services::discord::turn_presence;
#[cfg(feature = "test-support")]
pub use adk_discord::services::discord::turn_presence;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(not(feature = "test-support"))]
pub(crate) use runtime_bootstrap::shared_data_without_policy_for_tests;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(feature = "test-support")]
pub use runtime_bootstrap::shared_data_without_policy_for_tests;
pub(crate) use runtime_bootstrap::{GatewayReleaseError, request_gateway_release};
mod turn_teardown_clearance;
// #1446 stall-deadlock recovery: shared post-clear bookkeeping for the THREAD-GUARD
// + stall-watchdog cleanup paths so neither leaks `global_active` / cancel tokens.
pub use adk_runtime::services::discord::runtime_store;
macro_rules! __upper_host_vis_126 {
    ($v126_0:vis) => {
$v126_0 mod session_identity;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_126!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_126!(pub(crate));
use adk_discord::services::discord::session_idle_cleanup;
use adk_discord::services::discord::session_runtime;
use adk_discord::services::discord::session_status_hook;
pub(crate) use adk_discord::services::discord::settings;
pub(super) use adk_runtime::services::discord::session_transition;
pub(crate) mod shared_memory;
// #3038 S1/S2: extracted SharedData field clusters (named sub-structs + their
// dedicated inherent impls). See `shared_state::{QueuedPlaceholderState, SessionOverrideState}`.
use adk_discord::services::discord::shared_state;
use adk_discord::services::discord::single_message_panel;
macro_rules! __upper_host_vis_137 {
    ($v137_0:vis) => {
$v137_0 mod stall_recovery;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_137!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_137!();
mod startup_reclaim;
use adk_discord::services::discord::status_panel_orphan_store;
#[cfg(test)]
use adk_discord::services::discord::status_panel_singleton_store;
// #4891 Task #26 Slice 1: dormant pure proofs; no production caller or authority.
pub(crate) use adk_runtime::services::discord::session_notice;
macro_rules! __upper_host_vis_144 {
    ($v144_0:vis) => {
$v144_0 mod session_notice_delivery;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_144!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_144!(pub(crate));
mod status_panel_transition_v2;
use adk_discord::services::discord::task_notification_delivery;
pub(in crate::services::discord) use adk_discord::services::discord::task_supervisor;
use adk_engine::services::discord::synthetic_headless_message_id;
mod terminal_coordinate;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use adk_discord::services::discord::test_fixtures;
#[cfg(unix)]
use adk_discord::services::discord::tmux;
#[cfg(all(test, unix))]
pub(crate) use test_fixtures::{
    RestGuardForTest, claim_cross_channel_tmux_watcher_for_high_risk_test,
    gateway_context_for_test, input_mailbox_for_test, input_queue_path_for_test,
    ready_gateway_for_test, rest_for_test, revoke_notice_author_for_test,
};
#[cfg(test)]
pub(crate) use test_fixtures::{register_resume_watcher_for_tests, resume_owner_channel_for_tests};
// Keep the parent fixture path available to tests on every platform.
#[cfg(all(test, not(unix)))]
const _: fn(&SharedData, &str) -> Option<ChannelId> = resume_owner_channel_for_tests;

use adk_discord::services::discord::turn_completion_events;
#[cfg(test)]
use adk_discord::services::discord::turn_end_summary;

use adk_discord::services::discord::live_bridge;
#[cfg(unix)]
use adk_discord::services::discord::tmux_lifecycle;
#[cfg(unix)]
mod tmux_reaper;
#[cfg(all(test, unix))]
use adk_discord::services::discord::tmux_restart_handoff;
use adk_discord::services::discord::tmux_watcher_registry;
#[rustfmt::skip]
#[cfg(test)]
mod tmux_watcher_registry_restore_tests;
#[cfg(test)]
mod dl_herdr_terminate_test_host;
#[cfg(all(test, unix))]
mod dl_herdr_terminate_unix_test_host;
#[cfg(test)]
mod dl_misc_test_host;
#[cfg(all(test, unix))]
mod dl_misc_unix_test_host;
#[cfg(test)]
mod dl_recovery_engine_test_host;
#[cfg(all(test, unix))]
mod dl_recovery_engine_unix_test_host;
#[cfg(test)]
mod dl_tmux_watcher_test_host;
#[cfg(all(test, unix))]
mod dl_tmux_watcher_unix_test_host;
#[cfg(test)]
mod dl_turn_bridge_test_host;
#[cfg(all(test, unix))]
mod dl_turn_bridge_unix_test_host;
#[cfg(test)]
#[path = "dl_turn_finalizer_test_host.rs"]
mod dl_turn_finalizer_tests;
#[cfg(all(test, unix))]
mod dl_turn_finalizer_unix_test_host;
#[cfg(test)]
mod dl_turn_presence_test_host;
#[cfg(all(test, unix))]
mod dl_turn_presence_unix_test_host;
#[cfg(test)]
pub(crate) use adk_discord::services::discord::krx_session_host_test_host;
#[cfg(test)]
pub(crate) use adk_discord::services::discord::krx_tui_o_test_host;
#[cfg(test)]
mod relay_coord_tests;
#[cfg(any(unix, test))]
use adk_discord::services::discord::herdr_owner_port;
pub(crate) use adk_discord::services::discord::terminal_delivery_custody;
use adk_discord::services::discord::tui_direct_abort_marker;
use adk_discord::services::discord::tui_direct_pending_start;
#[cfg(any(unix, test))]
pub(crate) use herdr_owner_port::HERDR_OWNER_PORT;
macro_rules! __upper_host_vis_223 {
    ($v223_0:vis) => {
$v223_0 mod tui_prompt_relay;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_223!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_223!();
use adk_discord::services::discord::turn_bridge;
use adk_discord::services::discord::turn_finalizer;
pub(crate) use adk_runtime::services::discord::replay_policy;
#[cfg(all(test, unix))]
pub(crate) use tmux::commit_codex_watcher_restore_for_tests;
#[cfg(all(test, unix))]
pub(crate) use tmux::commit_codex_watcher_restore_to_empty_registry_for_tests;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(not(feature = "test-support"))]
pub(crate) use tui_prompt_relay::run_codex_rehydrate_pass_for_tests;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[cfg(feature = "test-support")]
pub use tui_prompt_relay::run_codex_rehydrate_pass_for_tests;
pub(crate) mod turn_lease;
use adk_discord::services::discord::turn_view_reconciler;
#[cfg(test)]
use adk_discord::services::discord::watcher_lifecycle_decision;
pub(crate) use adk_discord::services::discord::zombie_foreground_release;
#[cfg(test)]
pub(in crate::services::discord) use delivery_lease_cell::LeaseSnapshot;
pub(in crate::services::discord) use delivery_lease_cell::{
    DELIVERY_LEASE_DEADLINE_MS, DeliveryLeaseCell, DeliveryLeaseHeartbeat, LeaseHolder,
    LeaseOutcome, lease_now_ms,
};
#[cfg(unix)]
pub(crate) use recovery_engine::herdr_reader::local_reconnect_health as herdr_reconnect_health;
#[allow(unused_imports)]
pub(in crate::services) use relay_coord::TmuxRelayCoord;
#[allow(unused_imports)]
pub(in crate::services::discord) use tmux_watcher_registry::{
    TMUX_WATCHER_STALE_HEARTBEAT_MS, TmuxWatcherBinding, TmuxWatcherHandle, TmuxWatcherRegistry,
    TmuxWatcherRegistryGuard, lock_tmux_watcher_registry, tmux_watcher_now_ms,
};
pub(in crate::services::discord) use {
    crate::services::engine_runtime::relay_state::lease::DeliveryLeaseKey,
    relay_health::RelayFrontierToken,
};
// Bootstrap uses this entry point for the startup sweep.
pub(in crate::services::discord) use catch_up::catch_up_missed_messages;
#[cfg(test)]
pub(in crate::services::discord) use mailbox_finish::mailbox_finish_cancelled_turn;
#[cfg(test)]
pub(in crate::services::discord) use mailbox_finish::mailbox_finish_turn_if_matches;
pub(in crate::services::discord) use mailbox_finish::{
    MailboxLookup, mailbox_clear_channel, mailbox_clear_recovery_marker,
    mailbox_finish_cancelled_turn_on, mailbox_finish_judged_turn, mailbox_finish_turn,
    mailbox_finish_turn_if_matches_episode_started_before, unavailable_finish_turn_result,
};
pub(in crate::services::discord) use mailbox_probe::{
    mailbox_has_active_turn, mailbox_has_blocking_active_turn,
    mailbox_has_blocking_active_turn_or_unreachable,
};
pub(in crate::services::discord) use recovery_engine as recovery;
// #3038 S1: re-export the extracted cluster type so the `SharedData` field
// declaration and constructor literals reference it without a module-qualified
// path (surface freeze, #3294/#3295 pattern).
pub(crate) use crate::services::turn_orchestrator::HeadlessTurnStartError;
pub(crate) use queue_io::decision_drain;
pub(crate) use queue_io::input_ingress::takes_start as owner_takes_start;
#[cfg(all(test, unix))]
pub(crate) use queue_io::input_ingress::{
    ADOPTS as OWNER_ADOPTS_FOR_TEST, Hold as OwnerHoldForTest,
    execution as owner_execution_for_test, installed as input_owner_installed_for_test,
};
#[cfg(all(test, unix))]
pub(crate) use queue_io::input_owner::origin::Execution as OwnerExecutionForTest;
#[cfg(all(test, unix))]
pub(crate) use queue_io::input_owner::{
    drive as owner_drive_for_test, effect as owner_effect_for_test,
    held_watch as owner_held_watch_for_test, recovery as owner_recovery_for_test,
};
#[cfg(all(test, unix))]
pub(crate) use router::TurnKind;
#[cfg(any(test, feature = "test-support"))]
#[cfg(not(feature = "test-support"))]
pub(crate) use router::checkpoint_waits_for_admission;
#[cfg(any(test, feature = "test-support"))]
#[cfg(feature = "test-support")]
pub use router::checkpoint_waits_for_admission;
#[cfg(any(test, feature = "test-support"))]
#[cfg(not(feature = "test-support"))]
pub(crate) use router::execute_intake_turn_core;
#[cfg(any(test, feature = "test-support"))]
#[cfg(feature = "test-support")]
pub use router::execute_intake_turn_core;
#[cfg(unix)]
#[cfg(not(feature = "test-support"))]
pub(crate) use session_relay_sink::run_session_bound_discord_relay_supervisor;
#[cfg(unix)]
#[cfg(feature = "test-support")]
pub use session_relay_sink::run_session_bound_discord_relay_supervisor;
pub(in crate::services::discord) use shared_state::{
    PlaceholderState, PolicyRuntime, QueuedPlaceholderState, RuntimeHttpCache,
};
// #3038 S2: the cluster-D members were `pub(super)` on `SharedData` (visible up
// to `crate::services`), so the group type is re-exported with that same scope.
pub(in crate::services) use shared_state::SessionOverrideState;
// #3479 Item 3: the cluster members were `pub(super)` on `SharedData` (visible
// up to `crate::services`), so the group type is re-exported with that scope.
pub(in crate::services) use shared_state::DispatchRoutingState;
// #3038 S3: same scope rationale as S2 — the cluster-E members were
// `pub(super)` on `SharedData` (visible up to `crate::services`).
pub(in crate::services) use shared_state::RestartLifecycle;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::Duration;
#[cfg(test)]
use std::time::Instant;

use tokio::sync::Mutex;

#[cfg(test)]
use crate::services::agent_protocol::StreamMessage;
use crate::services::claude;
use crate::services::provider::{CancelToken, ProviderKind};
use crate::ui::ai_screen::{self, HistoryItem, HistoryType};
use adk_session::{build_adk_session_key, derive_adk_session_info};
#[cfg(test)]
pub(in crate::services) use compact_turn_authority::ManagedCompactTurnIdentity;
use formatting::truncate_str;
use inflight::InflightTurnState;
#[cfg(test)]
pub(crate) use inflight::lock_inflight_state_path;
pub(crate) use inflight::open_tui_thread_hints;
#[cfg(test)]
pub(crate) use inflight::policy_op;
pub(crate) use inflight::{clear_inflight_state, fence_custody_notice};
use placeholder_controller::queued_card_gate::{self, QueuedCardDisposition};
use poise::serenity_prelude as serenity;
pub(in crate::services::discord) use prompt_builder::load_channel_recent_context;
use prompt_builder::{RecoveryContextManifestInput, build_system_prompt_with_manifest};
pub(in crate::services::discord) use queue_dispatch::MailboxEnqueueOutcome;
#[cfg(test)]
use queue_dispatch::mailbox_take_next_soft_intervention;
#[cfg(test)]
use queue_dispatch::{
    mailbox_abandon_unclaimed_dispatch_after_success, mailbox_take_next_automatic_intervention,
};
use queue_dispatch::{mailbox_requeue_intervention_front, mailbox_restore_dequeued_head};
use recovery_engine::restore_inflight_turns;
use restart_report::flush_restart_reports;
use serenity::{ChannelId, MessageId, UserId};
use session_idle_cleanup::maybe_cleanup_sessions;
use session_status_hook::{
    post_canonical as post_adk_session_status_with_canonical_identity,
    post_channel_turn as post_adk_session_status_for_channel,
    post_legacy as post_adk_session_status,
};
use settings::{channel_upload_dir, cleanup_old_uploads, load_bot_settings, resolve_role_binding};
pub(super) use skills_scan::scan_skills;
use skills_scan::skill_dir_fingerprint_with_projects;
#[cfg(unix)]
use tmux::restore_tmux_watchers;
#[cfg(unix)]
use tmux_reaper::{cleanup_orphan_tmux_sessions, reap_dead_tmux_sessions};
use turn_bridge::{TurnBridgeContext, spawn_turn_bridge, tmux_runtime_paths};

pub(crate) use crate::services::turn_orchestrator::has_soft_intervention_at;
pub(crate) use prompt_builder::{DispatchProfile, PromptProfiles};
pub(crate) use runtime_bootstrap::RunBotContext;
pub(crate) use runtime_bootstrap::run_bot;

#[cfg(test)]
use crate::services::turn_orchestrator::QueuePersistenceContext;
pub(super) use crate::services::turn_orchestrator::{
    ChannelMailboxRegistry, Intervention, InterventionMode, PendingQueueItem,
};
use crate::services::turn_orchestrator::{
    ChannelMailboxSnapshot, FinishTurnResult, load_pending_dispatch_markers, load_pending_queues,
    warn_legacy_pending_queue_files,
};
pub use discord_io::{
    retry_failed_dm_notifications, send_file_to_channel, send_message_to_channel,
    send_message_to_user,
};
pub(in crate::services::discord) use dispatch_policy::{
    is_allowed_turn_sender, prepend_monitor_auto_turn_origin, resolve_announce_bot_user_id,
    should_phase2_recover_message, stale_dispatch_turn_for_text, strip_monitor_auto_turn_origin,
};
pub use settings::{
    load_discord_bot_launch_configs, resolve_discord_bot_provider, resolve_discord_token_by_hash,
};
// #2047 Finding 5 — expose the role-map resolver so HTTP channel lookups can deny channels that are
// not registered with this AgentDesk instance.
pub(crate) use settings::resolve_role_binding as resolve_channel_role_binding;

use adk_discord::services::discord::bot_runtime;
pub(super) use bot_runtime::Context;
#[cfg(unix)]
use bot_runtime::DEAD_SESSION_REAP_INTERVAL;
use bot_runtime::DEFERRED_RESTART_POLL_INTERVAL;
pub(super) use bot_runtime::Data;
pub(super) use bot_runtime::Error;
pub(super) use bot_runtime::IdleQueueKickoffChannelOutcome;
use bot_runtime::RESTART_REPORT_FLUSH_INTERVAL;
#[cfg(test)]
use bot_runtime::SESSION_MAX_IDLE;
use bot_runtime::UPLOAD_CLEANUP_INTERVAL;
use bot_runtime::UPLOAD_MAX_AGE;
pub(in crate::services::discord) use bot_runtime::advance_last_message_checkpoint;
#[cfg(test)]
pub(super) use bot_runtime::check_deferred_restart;
#[cfg(test)]
pub(crate) use bot_runtime::has_fresh_inflight_for_channel;
pub(in crate::services::discord) use bot_runtime::increment_global_active;
pub(crate) use bot_runtime::inflight_state_allows_idle_tmux_repair_for_channel;
pub(super) use bot_runtime::mark_reconcile_complete;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use bot_runtime::mark_reconcile_complete_for_test;
pub(in crate::services::discord) use bot_runtime::saturating_decrement_global_active;
pub(super) use bot_runtime::single_message_panel_enabled;
#[cfg(test)]
pub(super) use bot_runtime::status_update_interval;
#[cfg(test)]
pub(in crate::services::discord) use synthetic_headless_message_id::INTERNAL_MESSAGE_ID_START;
pub(in crate::services::discord) use synthetic_headless_message_id::is_internal_message_id;
/// Discord message length limit
pub(in crate::services::discord) use synthetic_headless_message_id::is_synthetic_headless_message_id_raw;

pub(crate) use bot_runtime::clear_inflight_state_for_channel;

pub(in crate::services::discord) use recovery_known_ids::{
    RecoveryKnownIdArm, queued_message_ids, recovery_known_arms_and_ids,
};

#[cfg(test)]
pub(crate) use crate::services::dispatches::thread_archive_defer::should_defer_thread_archive_pg;
pub(in crate::services::discord) use queue_io::{
    arm_slow_idle_queue_backstop_if_queue_nonempty, schedule_deferred_idle_queue_kickoff,
    schedule_deferred_idle_queue_kickoff_immediate, spawn_turn_completion_idle_queue_listener,
};

#[cfg(any(test, feature = "test-support"))]
#[cfg(not(feature = "test-support"))]
pub(crate) use router::try_intake_runtime_transition_after_redirect;
#[cfg(any(test, feature = "test-support"))]
#[cfg(feature = "test-support")]
pub use router::try_intake_runtime_transition_after_redirect;
#[cfg(test)]
pub(crate) use session_runtime::resume_launch_state_for_tests;
#[cfg(all(unix, any(test, feature = "test-support")))]
#[cfg(not(feature = "test-support"))]
pub(crate) use tui_prompt_relay::rehydration::rehydrate_codex_tui_binding_for_tests;
#[cfg(all(unix, any(test, feature = "test-support")))]
#[cfg(feature = "test-support")]
pub use tui_prompt_relay::rehydration::rehydrate_codex_tui_binding_for_tests;

use session_runtime::{
    DiscordSession, RuntimeChannelBindingStatus, WorktreeInfo, auto_restore_session,
    auto_restore_session_force, auto_restore_session_with_dm_hint, bootstrap_thread_session,
    create_git_worktree, detect_worktree_conflict, provider_handles_channel,
    rebind_channel_session, resolve_channel_category, resolve_is_dm_channel,
    resolve_reusable_worktree, resolve_runtime_channel_binding_status, resolve_thread_parent,
    synthetic_thread_channel_name, validate_live_channel_routing,
    validate_live_channel_routing_with_dm_hint,
};

use adk_discord::services::discord::bot_settings_state;
pub(super) use bot_settings_state::DiscordBotSettings;
pub(super) use bot_settings_state::ModelPickerPendingState;

pub(super) use crate::services::engine_runtime::session::CoreState;

use adk_discord::services::discord::shared_data;
#[cfg(any(test, feature = "test-support"))]
#[cfg(not(feature = "test-support"))]
pub(crate) use runtime_bootstrap::test_fixture::make_shared_data_for_tests;
#[cfg(any(test, feature = "test-support"))]
#[cfg(feature = "test-support")]
pub use runtime_bootstrap::test_fixture::make_shared_data_for_tests;
#[cfg(test)]
pub(super) use runtime_bootstrap::test_fixture::make_shared_data_for_tests_with_barrier;
#[cfg(any(test, feature = "test-support"))]
#[cfg(not(feature = "test-support"))]
pub(crate) use runtime_bootstrap::test_fixture::make_shared_data_for_tests_with_storage;
#[cfg(any(test, feature = "test-support"))]
#[cfg(feature = "test-support")]
pub use runtime_bootstrap::test_fixture::make_shared_data_for_tests_with_storage;
pub(crate) use shared_data::SharedData;

use queue_dispatch::persistence_context as queue_persistence_context;

use adk_discord::services::discord::mailbox_ops;
#[cfg(test)]
use mailbox_ops::idle_queue_snapshot_has_kickable_backlog;
#[cfg(test)]
use mailbox_ops::idle_queue_take_next_soft_if_ready;
pub(in crate::services::discord) use mailbox_ops::mailbox_abandon_pending_dispatch;
use mailbox_ops::mailbox_clear_pending_dispatch_reservation;
use mailbox_ops::mailbox_enqueue_intervention;
use mailbox_ops::mailbox_has_pending_soft_queue;
use mailbox_ops::mailbox_hydrate_pending_queue_from_disk;
use mailbox_ops::mailbox_merge_restored_dispatch_marker;
use mailbox_ops::mailbox_merge_restored_queue_items;
use mailbox_ops::mailbox_queue_snapshots;
use mailbox_ops::mailbox_restart_drain_all;
use mailbox_ops::mailbox_snapshot;
use mailbox_ops::mailbox_try_start_turn;
use mailbox_ops::mailbox_try_start_turn_kinded;
#[cfg(test)]
use mailbox_ops::maybe_schedule_catch_up_retry_after_queue_drain;
pub(crate) use mailbox_ops::record_turn_stop_tombstone;

use adk_discord::services::discord::mailbox_stop;
use mailbox_stop::mailbox_cancel_active_turn;

#[cfg(test)]
use queue_io::mailbox_recovery_kickoff;

use adk_discord::services::discord::queue_exit;
#[cfg(test)]
use queue_exit::QueueExitVisibleCard;
use queue_exit::apply_queue_exit_feedback;
pub(in crate::services::discord) use queue_exit::drain_pending_queue_exit_placeholder_clears;
pub(in crate::services::discord) use queue_exit::drain_pending_queue_exit_placeholder_clears_with;
#[cfg(test)]
use queue_exit::queue_exit_drain_queued_placeholders;
pub(in crate::services::discord) use queue_exit::queue_exit_feedback_emoji;

#[cfg(test)]
pub(in crate::services::discord) use queue_dispatch::busy_followup_retry::requeue_inflight_for_followup_retry as mailbox_requeue_inflight_for_followup_retry;

#[cfg(test)]
use queue_dispatch::kickoff::kickoff_idle_queue_channel;
use queue_dispatch::kickoff::kickoff_idle_queues;

use discord_io::{check_auth, check_owner, rate_limit_wait, try_handle_pending_dm_reply};

#[cfg(test)]
pub(crate) use recovery_engine::{codex_rebind_spawn_for_tests, codex_restart_output_for_tests};
#[cfg(all(test, unix))]
pub(crate) use tmux::tmux_output_stream::{
    codex_native_read_for_tests, codex_source_witness_present_for_tests,
};

pub(super) use adk_discord::services::discord::routine_presentation;
