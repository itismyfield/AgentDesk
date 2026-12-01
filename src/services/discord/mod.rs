use crate::services::engine_runtime::EngineRuntime;
mod abandon_request_store;
mod adk_session;
pub(crate) mod admin_host_guard;
pub(crate) mod agent_handoff;
pub(crate) mod agentdesk_config;
mod answer_flush_barrier;
pub(crate) use adk_engine::services::discord::busy_followup_retry_store;
#[cfg(unix)]
pub(crate) mod herdr_terminate;
pub(crate) mod session_locator;
// #3479 item-2: restart-gap message recovery extracted to its catch-up sibling.
mod catch_up;
pub(crate) use adk_runtime::services::discord::codex_absence;
mod commands;
mod compact_turn_authority;
mod completion_footer_metadata;
pub(crate) mod decision_forums;
pub(crate) mod decisions;
pub(crate) mod delegation_card;
mod delete_ownership;
mod delivery_lease_cell;
mod delivery_lease_key;
mod destructive_cancel_gate;
mod discord_io;
pub(crate) mod dispatch_policy;
pub(crate) mod e2e_control;
mod footer_retirement;
mod footer_view_reconciler;
pub(crate) mod formatting;
mod gateway;
mod gateway_queue_owner;
pub(crate) mod health;
pub(crate) mod host_defer_gate;
pub(crate) mod host_key_derivation;
pub(crate) mod host_liveness;
pub(crate) mod host_teardown_gate;
pub(crate) mod http;
mod id_bridge;
mod idle_detector;
mod idle_relay_drift;
mod inflight;
#[cfg(test)]
pub(crate) use inflight::read_only_owner_snapshot::{
    CodexEpisodeOwnerSnapshot, codex_episode_snapshot, save_actual_episode_for_tests,
};
pub(crate) use inflight::{install_codex_absence_reader, install_engine_probes};
mod inflight_heartbeat_sweeper;
pub(crate) use adk_engine::services::discord::inject_disposition;
pub(crate) use adk_engine::services::discord::internal_api;
mod jsonl_watcher;
mod mailbox_finish;
mod mailbox_probe;
mod mcp_credential_watcher;
mod metrics;
mod model_catalog;
mod model_picker_interaction;
pub(crate) mod monitoring_status;
pub(crate) use adk_runtime::services::discord::org_schema;
#[cfg(test)]
pub(crate) mod org_writer;
pub(crate) mod outbound;
mod placeholder_cleanup;
mod placeholder_controller;
mod placeholder_live_events;
mod placeholder_sweeper;
pub(crate) mod prompt_builder;
mod queue_dispatch;
pub(crate) mod queue_io;
mod queue_marker;
mod queue_overflow_dlq;
mod queue_reactions;
// #5191: catch-up recovery dedup identity set (queue + active + reservation).
mod queued_placeholders_store;
mod reaction_cleanup;
mod reaction_lifecycle;
mod readopted_mailbox_ledger;
use adk_engine::services::discord::recovery_known_ids;
mod relay_coord;
mod relay_health;
pub(crate) mod relay_recovery;
mod replace_outcome_policy;
pub(crate) use adk_runtime::services::discord::response_sanitizer;
// #3983 item4: one-shot top session banner emit + dual-path (sink/watcher) de-dup.
mod session_banner;
#[cfg(unix)]
mod session_relay_sink;
#[cfg(unix)]
pub(crate) use session_relay_sink::journal::append_exact_metadata;
#[cfg(all(test, unix))]
pub(crate) use session_relay_sink::journal::install_exact_append;
#[cfg(all(test, unix))]
pub(crate) use session_relay_sink::journal::{
    exact_duplicate_pg_full_fields_and_legacy_same_key_other_attempt,
    exact_namespace_pg_old_reader_and_legacy_binding_bytes_unchanged,
};
mod sidecar_interaction;
// #2011 Phase 5.3: standalone JSONL → Discord relay loop on cluster-standby nodes (leader uses tmux_watcher's relay path).
#[cfg(unix)]
mod standby_relay;
// #1074: landing zone for the future recovery-engine module split (restart / runtime / manual_rebind; see `docs/recovery-paths.md`). Named `recovery_paths` to avoid shadowing the `recovery_engine as recovery` alias until the split lands.
mod recovery_engine;
mod recovery_paths;
mod restart_mode;
// Scheduled-delivery isolation mark and outcome settlement for inflight turns.
mod scheduled_turn;
// Execution receipts of every row-removing ending, and settlement of rows kept marked.
mod receipt_settle;
pub(crate) use receipt_settle::settle_v2_drops;
// #1074: session identity parsing SSoT (legacy + namespaced session_key forms).
pub(crate) mod restart_report;
mod router;
mod runtime_bootstrap;
#[cfg(all(test, unix))]
pub(crate) use runtime_bootstrap::shared_data_without_policy_for_tests;
pub(crate) use runtime_bootstrap::{GatewayReleaseError, request_gateway_release};
pub(in crate::services::discord) mod semantic_boundaries;
mod skills_scan;
mod turn_presence;
mod turn_teardown_clearance;
// #1446 stall-deadlock recovery: shared post-clear bookkeeping for the THREAD-GUARD
// + stall-watchdog cleanup paths so neither leaks `global_active` / cancel tokens.
pub use adk_runtime::services::discord::runtime_store;
// #3646 OBSERVATION-ONLY: pure payload builders + owner-split derivation for the
// relay flight recorder's two-signal owner separation and the three terminal
// lifecycle events. No relay/cleanup behaviour lives here.
mod relay_owner_observability;
pub(crate) mod session_canonical_identity;
pub(crate) mod session_identity;
mod session_idle_cleanup;
mod session_runtime;
mod session_status_hook;
pub(super) use adk_runtime::services::discord::session_transition;
pub(crate) mod settings;
pub(crate) mod shared_memory;
// #3038 S1/S2: extracted SharedData field clusters (named sub-structs + their
// dedicated inherent impls). See `shared_state::{QueuedPlaceholderState, SessionOverrideState}`.
mod shared_state;
mod single_message_panel;
mod stall_recovery;
mod startup_reclaim;
mod status_panel_orphan_store;
mod status_panel_singleton_store;
// #4891 Task #26 Slice 1: dormant pure proofs; no production caller or authority.
pub(crate) use adk_runtime::services::discord::session_notice;
pub(crate) mod session_notice_delivery;
mod status_panel_transition_v2;
pub(in crate::services::discord) mod streaming_finalizer;
use adk_engine::services::discord::synthetic_headless_message_id;
mod task_notification_delivery;
pub(in crate::services::discord) mod task_supervisor;
mod terminal_coordinate;
#[cfg(test)]
mod test_fixtures;
#[cfg(unix)]
mod tmux;
#[cfg(all(test, unix))]
pub(crate) use test_fixtures::RestGuardForTest;
#[cfg(all(test, unix))]
pub(crate) use test_fixtures::claim_cross_channel_tmux_watcher_for_high_risk_test;
#[cfg(all(test, unix))]
pub(crate) use test_fixtures::gateway_context_for_test;
#[cfg(all(test, unix))]
pub(crate) use test_fixtures::input_mailbox_for_test;
#[cfg(all(test, unix))]
pub(crate) use test_fixtures::input_queue_path_for_test;
#[cfg(all(test, unix))]
pub(crate) use test_fixtures::ready_gateway_for_test;
#[cfg(test)]
pub(crate) use test_fixtures::register_resume_watcher_for_tests;
#[cfg(all(test, unix))]
pub(crate) use test_fixtures::rest_for_test;
#[cfg(test)]
pub(crate) use test_fixtures::resume_owner_channel_for_tests;
#[cfg(all(test, unix))]
pub(crate) use test_fixtures::revoke_notice_author_for_test;

#[cfg(unix)]
use adk_engine::services::discord::tmux_error_detect;
mod turn_completion_events;
mod turn_end_summary;
pub(in crate::services::discord) mod turn_end_wip_warning;

mod live_bridge;
#[cfg(unix)]
mod tmux_lifecycle;
#[cfg(unix)]
mod tmux_overload_retry;
#[cfg(unix)]
mod tmux_reaper;
#[cfg(unix)]
mod tmux_restart_handoff;
mod tmux_watcher_registry;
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
mod krx_claude_tests;
#[cfg(all(test, unix))]
mod krx_claude_unix_tests;
#[cfg(test)]
mod krx_config_tests;
pub(crate) mod krx_session_host_test_host;
pub(crate) mod krx_tui_o_test_host;
#[cfg(test)]
mod relay_coord_tests;
pub(crate) mod terminal_delivery_custody;
mod tui_direct_abort_marker;
mod tui_direct_pending_start;
#[cfg(any(unix, test))]
pub(crate) use tui_direct_pending_start::turn_retirement::claude::note_ended as note_takeover_ended;
#[cfg(any(unix, test))]
mod herdr_owner_port;
#[cfg(any(unix, test))]
pub(crate) use herdr_owner_port::HERDR_OWNER_PORT;
#[cfg(test)]
pub(crate) use tui_direct_pending_start::turn_retirement::claude::{
    confirmed_now as claude_takeover_confirmed_now, tests::seed_takeover as seed_claude_takeover,
};
mod tui_prompt_relay;
pub(crate) use adk_runtime::services::discord::replay_policy;
use adk_runtime::services::discord::tui_task_card;
#[cfg(test)]
pub(crate) use session_notice::input_notice::input_notice_content;
#[cfg(all(test, unix))]
pub(crate) use tmux::commit_codex_watcher_restore_for_tests;
#[cfg(all(test, unix))]
pub(crate) use tmux::commit_codex_watcher_restore_to_empty_registry_for_tests;
#[cfg(all(test, unix))]
pub(crate) use tui_prompt_relay::run_codex_rehydrate_pass_for_tests;
mod turn_bridge;
#[allow(clippy::too_many_arguments)]
mod turn_finalizer;
pub(crate) mod turn_lease;
mod turn_view_reconciler;
#[path = "watchers/lifecycle_decision.rs"]
mod watcher_lifecycle_decision;
pub(crate) mod zombie_foreground_release; // #5176 cancel/mailbox-release authority
pub(in crate::services::discord) use delivery_lease_cell::{
    DELIVERY_LEASE_DEADLINE_MS, DELIVERY_LEASE_HEARTBEAT_MS, DeliveryLeaseCell,
    DeliveryLeaseHeartbeat, LeaseHolder, LeaseOutcome, LeaseSnapshot, lease_now_ms,
};
pub(crate) use recovery_engine::CapturedReadyDeliveryCommit;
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
    relay_health::{RelayFrontierMutationGuard, RelayFrontierToken},
};
// Bootstrap uses this entry point for the startup sweep.
pub(in crate::services::discord) use catch_up::catch_up_missed_messages;
#[cfg(test)]
pub(in crate::services::discord) use mailbox_finish::mailbox_finish_cancelled_turn;
pub(in crate::services::discord) use mailbox_finish::{
    MailboxLookup, mailbox_clear_channel, mailbox_clear_recovery_marker,
    mailbox_finish_cancelled_turn_on, mailbox_finish_judged_turn, mailbox_finish_turn,
    mailbox_finish_turn_if_matches, mailbox_finish_turn_if_matches_episode_started_before,
    unavailable_finish_turn_result,
};
#[cfg(unix)]
pub(in crate::services::discord) use mailbox_probe::{
    mailbox_blocks_session_idle_commit, mailbox_has_active_turn_or_unreachable,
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
pub(crate) use queue_io::input_owner::claude_handoff::observe_busy as observe_owned_claude_busy_for_test;
#[cfg(all(test, unix))]
pub(crate) use queue_io::input_owner::origin::Execution as OwnerExecutionForTest;
#[cfg(all(test, unix))]
pub(crate) use queue_io::input_owner::{
    drive as owner_drive_for_test, effect as owner_effect_for_test,
    held_watch as owner_held_watch_for_test, recovery as owner_recovery_for_test,
};
#[cfg(all(test, unix))]
pub(crate) use router::TurnKind;
#[cfg(test)]
pub(crate) use router::{checkpoint_waits_for_admission, execute_intake_turn_core};
#[cfg(unix)]
pub(crate) use session_relay_sink::run_session_bound_discord_relay_supervisor;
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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;

use crate::services::agent_protocol::{DEFAULT_ALLOWED_TOOLS, StreamMessage};
use crate::services::claude;
use crate::services::provider::{CancelToken, ProviderKind, ReadOutputResult};
use crate::services::turn_orchestrator::ChannelMailboxHandle;
use crate::services::turn_orchestrator::HasPendingSoftQueueResult;
use crate::ui::ai_screen::{self, HistoryItem, HistoryType};
use adk_session::{
    build_adk_session_key, derive_adk_session_info, lookup_pending_dispatch_for_thread,
    parse_dispatch_id,
};
pub(in crate::services) use compact_turn_authority::ManagedCompactTurnIdentity;
use compact_turn_authority::compact_eligible_turn_source;
use formatting::{format_for_discord, format_tool_input, send_long_message_raw, truncate_str};
use inflight::InflightTurnState;
#[cfg(test)]
pub(crate) use inflight::lock_inflight_state_path;
pub(crate) use inflight::open_tui_thread_hints;
#[cfg(test)]
use inflight::save_inflight_state;
pub(crate) use inflight::{clear_inflight_state, fence_custody_notice, policy_op};
use placeholder_controller::queued_card_gate::{self, QueuedCardDisposition, QueuedCardTeardown};
use poise::serenity_prelude as serenity;
pub(in crate::services::discord) use prompt_builder::load_channel_recent_context;
use prompt_builder::{RecoveryContextManifestInput, build_system_prompt_with_manifest};
pub(in crate::services::discord) use queue_dispatch::MailboxEnqueueOutcome;
#[cfg(test)]
use queue_dispatch::mailbox_take_next_soft_intervention;
use queue_dispatch::{
    AutomaticQueueProgression, MailboxTakeNextSoftOutcome,
    automatic_progression as automatic_queue_progression,
    mailbox_abandon_unclaimed_dispatch_after_success, mailbox_requeue_intervention_front,
    mailbox_restore_dequeued_head, mailbox_take_next_automatic_intervention,
};
use recovery_engine::restore_inflight_turns;
use restart_report::flush_restart_reports;
use serenity::{ChannelId, MessageId, UserId};
#[cfg(test)]
use session_idle_cleanup::mark_session_disconnected_for_idle_cleanup;
use session_idle_cleanup::maybe_cleanup_sessions;
use session_status_hook::{
    post_canonical as post_adk_session_status_with_canonical_identity,
    post_channel_turn as post_adk_session_status_for_channel,
    post_legacy as post_adk_session_status,
};
use settings::{
    RoleBinding, channel_upload_dir, cleanup_old_uploads, load_bot_settings,
    load_last_session_path, resolve_role_binding,
    validate_bot_channel_routing_with_provider_channel,
};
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
use crate::services::turn_orchestrator::{
    ActiveTurnKind, CancelActiveTurnResult, CancelQueuedMessageResult, ChannelMailboxSnapshot,
    FinishTurnResult, HydratePendingQueueResult, PENDING_USER_DISPATCH_LEASE_ORPHAN_AFTER,
    QueueExitEvent, QueueExitKind, RecoveryKickoffResult, VALVE_CLEARED_DISPATCH_MARKER_GRACE,
    load_channel_pending_dispatch_marker, load_pending_dispatch_markers, load_pending_queues,
    warn_legacy_pending_queue_files,
};
pub(super) use crate::services::turn_orchestrator::{
    ChannelMailboxRegistry, Intervention, InterventionMode, PendingQueueItem,
};
pub use discord_io::{
    retry_failed_dm_notifications, send_file_to_channel, send_message_to_channel,
    send_message_to_user,
};
pub(in crate::services::discord) use dispatch_policy::{
    is_allowed_turn_sender, prepend_monitor_auto_turn_origin, resolve_announce_bot_user_id,
    should_phase2_recover_message, stale_dispatch_turn_for_queued_intervention,
    stale_dispatch_turn_for_text, strip_monitor_auto_turn_origin,
};
pub use settings::{
    load_discord_bot_launch_configs, resolve_discord_bot_provider, resolve_discord_token_by_hash,
};
// #2047 Finding 5 — expose the role-map resolver so HTTP channel lookups can deny channels that are
// not registered with this AgentDesk instance.
pub(crate) use settings::resolve_role_binding as resolve_channel_role_binding;

/// Discord message length limit

#[cfg(test)]
pub(in crate::services::discord) use synthetic_headless_message_id::SYNTHETIC_HEADLESS_MESSAGE_ID_FLOOR;
pub(in crate::services::discord) use synthetic_headless_message_id::is_synthetic_headless_message_id_raw;
pub(in crate::services::discord) use synthetic_headless_message_id::{
    INTERNAL_MESSAGE_ID_START, is_internal_message_id,
};
mod bot_runtime;
pub(super) use bot_runtime::Context;
#[cfg(unix)]
use bot_runtime::DEAD_SESSION_REAP_INTERVAL;
use bot_runtime::DEFERRED_RESTART_POLL_INTERVAL;
pub(super) use bot_runtime::Data;
pub(super) use bot_runtime::Error;
pub(super) use bot_runtime::IdleQueueKickoffChannelOutcome;
use bot_runtime::RESTART_REPORT_FLUSH_INTERVAL;
use bot_runtime::SESSION_CLEANUP_INTERVAL;
use bot_runtime::SESSION_MAX_IDLE;
use bot_runtime::UPLOAD_CLEANUP_INTERVAL;
use bot_runtime::UPLOAD_MAX_AGE;
pub(in crate::services::discord) use bot_runtime::advance_last_message_checkpoint;
#[cfg(test)]
pub(super) use bot_runtime::check_deferred_restart;
pub(crate) use bot_runtime::has_fresh_inflight_for_channel;
#[cfg(test)]
use bot_runtime::increment_counter;
pub(in crate::services::discord) use bot_runtime::increment_global_active;
pub(crate) use bot_runtime::inflight_state_allows_idle_tmux_repair_for_channel;
pub(super) use bot_runtime::mark_reconcile_complete;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use bot_runtime::mark_reconcile_complete_for_test;
pub(in crate::services::discord) use bot_runtime::saturating_decrement_counter;
pub(in crate::services::discord) use bot_runtime::saturating_decrement_global_active;
pub(super) use bot_runtime::single_message_panel_enabled;
pub(super) use bot_runtime::status_update_interval;

pub(crate) use bot_runtime::clear_inflight_state_for_channel;

pub(in crate::services::discord) use recovery_known_ids::{
    RecoveryKnownIdArm, queued_message_ids, recovery_known_arms_and_ids,
};

#[cfg(test)]
#[path = "mod_tests/last_message_checkpoint_tests.rs"]
mod last_message_checkpoint_tests;

#[cfg(test)]
pub(crate) use crate::services::dispatches::thread_archive_defer::should_defer_thread_archive_pg;
pub(in crate::services::discord) use queue_io::{
    arm_slow_idle_queue_backstop_if_queue_nonempty, schedule_deferred_idle_queue_kickoff,
    schedule_deferred_idle_queue_kickoff_immediate, spawn_turn_completion_idle_queue_listener,
};

#[cfg(test)]
pub(crate) use router::try_intake_runtime_transition_after_redirect;
#[cfg(test)]
pub(crate) use session_runtime::resume_launch_state_for_tests;
#[cfg(all(unix, test))]
pub(crate) use tui_prompt_relay::rehydration::rehydrate_codex_tui_binding_for_tests;

#[cfg(test)]
#[path = "mod_tests/global_active_counter_tests.rs"]
mod global_active_counter_tests;

use session_runtime::{
    DiscordSession, RuntimeChannelBindingStatus, WorktreeInfo, auto_restore_session,
    auto_restore_session_force, auto_restore_session_with_dm_hint, bootstrap_thread_session,
    create_git_worktree, detect_worktree_conflict, provider_handles_channel,
    rebind_channel_session, resolve_channel_category, resolve_is_dm_channel,
    resolve_reusable_worktree, resolve_runtime_channel_binding_status, resolve_thread_parent,
    select_restored_session_path, synthetic_thread_channel_name, validate_live_channel_routing,
    validate_live_channel_routing_with_dm_hint,
};

mod bot_settings_state;
use bot_settings_state::CHANNEL_ROSTER_MAX_USERS;
pub(super) use bot_settings_state::DiscordBotSettings;
pub(super) use bot_settings_state::ModelPickerPendingState;
pub(super) use bot_settings_state::UserRecord;

pub(super) use crate::services::engine_runtime::session::CoreState;

mod shared_data;
#[cfg(test)]
pub(crate) use runtime_bootstrap::test_fixture::make_shared_data_for_tests;
#[cfg(test)]
pub(super) use runtime_bootstrap::test_fixture::make_shared_data_for_tests_with_barrier;
#[cfg(test)]
pub(crate) use runtime_bootstrap::test_fixture::make_shared_data_for_tests_with_storage;
pub(crate) use shared_data::SharedData;

use queue_dispatch::persistence_context as queue_persistence_context;

mod mailbox_ops;
use mailbox_ops::cleanup_retry_inflight_blocks_idle_kickoff;
use mailbox_ops::ensure_cancel_token_bound_from_inflight_state;
use mailbox_ops::idle_queue_channel_has_kickable_backlog;
use mailbox_ops::idle_queue_snapshot_has_kickable_backlog;
use mailbox_ops::idle_queue_snapshot_has_pending_or_marker_backlog;
use mailbox_ops::idle_queue_take_next_soft_if_ready;
use mailbox_ops::infer_inflight_tmux_session_for_channel;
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
use mailbox_ops::maybe_schedule_catch_up_retry_after_queue_drain;
pub(crate) use mailbox_ops::record_turn_stop_tombstone;

mod mailbox_stop;
use mailbox_stop::mailbox_cancel_active_turn;

use queue_io::mailbox_recovery_kickoff;

mod queue_exit;
use queue_exit::QueueExitVisibleCard;
use queue_exit::apply_queue_exit_feedback;
pub(in crate::services::discord) use queue_exit::drain_pending_queue_exit_placeholder_clears;
pub(in crate::services::discord) use queue_exit::drain_pending_queue_exit_placeholder_clears_with;
pub(in crate::services::discord) use queue_exit::enqueue_internal_followup;
use queue_exit::queue_exit_card_body;
#[cfg(test)]
use queue_exit::queue_exit_drain_queued_placeholders;
pub(in crate::services::discord) use queue_exit::queue_exit_feedback_emoji;

use queue_exit::QueueExitPendingPlaceholderDeleter;

#[cfg(test)]
#[path = "mod_tests/queue_exit_feedback_reconciler_tests.rs"]
mod queue_exit_feedback_reconciler_tests;

#[cfg(test)]
pub(in crate::services::discord) use queue_dispatch::busy_followup_retry::requeue_inflight_for_followup_retry as mailbox_requeue_inflight_for_followup_retry;

#[cfg(test)]
#[path = "mod_tests/followup_retry_requeue_tests.rs"]
mod followup_retry_requeue_tests;

use queue_dispatch::kickoff::{
    kickoff_idle_queue_channel, kickoff_idle_queues, kickoff_idle_queues_with_deps,
};

use discord_io::{check_auth, check_owner, rate_limit_wait, try_handle_pending_dm_reply};

// ─── Event handler ───────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "mod_tests/idle_cleanup_selector_tests.rs"]
mod idle_cleanup_selector_tests;

// ─── Slash commands (extracted to commands/ module) ──────────────────────────

// Command functions removed — see commands/ submodule.
// Remaining in mod.rs: detect_worktree_conflict, create_git_worktree, cleanup_git_worktree,
// send_file_to_channel, send_message_to_channel, send_message_to_user, auto_restore_session,
// bootstrap_thread_session, resolve_channel_category, and other non-command functions.

// ─── Text message → Claude AI ───────────────────────────────────────────────

// #3167 — a queued external USER intervention must be kickable while a
// low-priority Background turn (monitor relay / self-paced TUI loop) holds the
// active-turn slot, and the dequeue gate must cancel the background token so
// the slot is released and the user turn can claim it.
#[cfg(test)]
#[path = "mod_tests/idle_queue_background_supersede_tests.rs"]
mod idle_queue_background_supersede_tests;

// #3038 S0 — characterization tests for the queued-placeholder cluster (cluster
// C) method surface. These fix the observable behaviour (map round-trips,
// sidecar mirroring, ownership recheck branches, and per-channel persist-lock
// identity) BEFORE the field group is extracted into `QueuedPlaceholderState`,
// so the same tests passing unchanged after the move is the equivalence proof.
// The tests call only the method surface (never the fields directly).
#[cfg(test)]
#[path = "mod_tests/queued_placeholder_cluster_characterization_tests.rs"]
mod queued_placeholder_cluster_characterization_tests;

#[cfg(test)]
pub(crate) use recovery_engine::{codex_rebind_spawn_for_tests, codex_restart_output_for_tests};
#[cfg(all(test, unix))]
pub(crate) use tmux::tmux_output_stream::{
    codex_native_read_for_tests, codex_source_witness_present_for_tests,
};

pub(super) mod routine_presentation;

#[cfg(all(test, unix))]
pub(crate) use tmux::first_terminal_plan;
