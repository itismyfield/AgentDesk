//! Discord delivery and session relay crate, built from the files in place; the parent re-exports each module.
#![recursion_limit = "256"]
#![deny(clippy::drop_non_drop)]
#![deny(clippy::await_holding_lock)]
#![deny(clippy::mistyped_literal_suffixes)]
#![deny(clippy::correctness)]
// The parent's crate-wide style/complexity debt list, carried with the modules it covered.
#![allow(
    clippy::absurd_extreme_comparisons,
    clippy::assertions_on_constants,
    clippy::bind_instead_of_map,
    clippy::bool_assert_comparison,
    clippy::clone_on_copy,
    clippy::collapsible_if,
    clippy::collapsible_str_replace,
    clippy::derivable_impls,
    clippy::doc_lazy_continuation,
    clippy::doc_overindented_list_items,
    clippy::double_ended_iterator_last,
    clippy::empty_line_after_doc_comments,
    clippy::err_expect,
    clippy::explicit_auto_deref,
    clippy::explicit_counter_loop,
    clippy::field_reassign_with_default,
    clippy::filter_next,
    clippy::if_same_then_else,
    clippy::items_after_test_module,
    clippy::iter_cloned_collect,
    clippy::let_and_return,
    clippy::let_unit_value,
    clippy::let_underscore_future,
    clippy::manual_clamp,
    clippy::manual_contains,
    clippy::manual_inspect,
    clippy::manual_is_multiple_of,
    clippy::manual_map,
    clippy::manual_pattern_char_comparison,
    clippy::manual_range_contains,
    clippy::manual_range_patterns,
    clippy::manual_repeat_n,
    clippy::manual_str_repeat,
    clippy::manual_strip,
    clippy::manual_unwrap_or,
    clippy::manual_unwrap_or_default,
    clippy::map_identity,
    clippy::needless_as_bytes,
    clippy::needless_borrow,
    clippy::needless_borrows_for_generic_args,
    clippy::needless_lifetimes,
    clippy::needless_option_as_deref,
    clippy::needless_range_loop,
    clippy::needless_return,
    clippy::nonminimal_bool,
    clippy::obfuscated_if_else,
    clippy::option_as_ref_deref,
    clippy::overly_complex_bool_expr,
    clippy::print_literal,
    clippy::ptr_arg,
    clippy::question_mark,
    clippy::redundant_closure,
    clippy::redundant_guards,
    clippy::redundant_locals,
    clippy::redundant_pattern_matching,
    clippy::single_char_add_str,
    clippy::single_match,
    clippy::suspicious_open_options,
    clippy::trim_split_whitespace,
    clippy::unnecessary_cast,
    clippy::unnecessary_filter_map,
    clippy::unnecessary_lazy_evaluations,
    clippy::unnecessary_map_or,
    clippy::unnecessary_sort_by,
    clippy::unnecessary_to_owned,
    clippy::unnecessary_unwrap,
    clippy::unusual_byte_groupings,
    clippy::useless_conversion,
    clippy::useless_format
)]

// Lower modules under the paths the Discord sources name them by.
pub(crate) use adk_engine::api_caller_observability;
pub(crate) use adk_engine::app_state;
pub(crate) use adk_engine::compat;
pub(crate) use adk_engine::dispatch;
pub(crate) use adk_engine::engine;
pub(crate) use adk_engine::github;
pub(crate) use adk_engine::kanban;
pub(crate) use adk_engine::manual_intervention;
pub(crate) use adk_engine::reconcile;
pub(crate) use adk_engine::supervisor;
pub(crate) use adk_engine::ui;
#[cfg(test)]
pub(crate) use adk_runtime::auto_queue_log;
pub(crate) use adk_runtime::config;
pub(crate) use adk_runtime::config_live_reload;
pub(crate) use adk_runtime::credential;
pub(crate) use adk_runtime::db;
pub(crate) use adk_runtime::domain;
pub(crate) use adk_runtime::error;
pub(crate) use adk_runtime::eventbus;
#[cfg(unix)]
pub(crate) use adk_runtime::intake_consent_authority;
pub(crate) use adk_runtime::logging;
#[cfg(test)]
pub(crate) use adk_runtime::phase_gate;
pub(crate) use adk_runtime::pipeline;
pub(crate) use adk_runtime::queue_contract;
pub(crate) use adk_runtime::receipt;
pub(crate) use adk_runtime::runtime_layout;
pub(crate) use adk_runtime::utils;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use adk_test_support::test_support;

#[cfg(test)]
pub(crate) use adk_runtime::config::test_env::panic_probe as test_env_panic_probe;

pub mod services {
    pub(crate) use adk_engine::services::agent_channels;
    pub(crate) use adk_engine::services::agents;
    pub(crate) use adk_engine::services::api_friction;
    pub(crate) use adk_engine::services::auto_queue;
    pub(crate) use adk_engine::services::automation_candidate_contract;
    pub(crate) use adk_engine::services::automation_candidate_materializer;
    pub(crate) use adk_engine::services::calendar_sync;
    pub(crate) use adk_engine::services::campaign_execution;
    pub(crate) use adk_engine::services::codex_tmux_wrapper;
    pub(crate) use adk_engine::services::decision_gate;
    pub(crate) use adk_engine::services::discord_config_audit;
    pub(crate) use adk_engine::services::discord_dm_reply_store;
    pub(crate) use adk_engine::services::dispatch_watchdog;
    pub(crate) use adk_engine::services::dispatched_sessions;
    pub(crate) use adk_engine::services::dispatches;
    pub(crate) use adk_engine::services::dispatches_followup;
    pub(crate) use adk_engine::services::engine_runtime;
    pub(crate) use adk_engine::services::escalation_cooldown;
    pub(crate) use adk_engine::services::explicit_auth_route;
    pub(crate) use adk_engine::services::github_issue_creation;
    pub(crate) use adk_engine::services::hang_forensics;
    pub(crate) use adk_engine::services::health_diagnostics;
    pub(crate) use adk_engine::services::imsg_reply;
    #[cfg(test)]
    pub(crate) use adk_engine::services::issue_announcements;
    pub(crate) use adk_engine::services::kakao;
    pub(crate) use adk_engine::services::kakao_message;
    pub(crate) use adk_engine::services::kanban;
    pub(crate) use adk_engine::services::kanban_cards;
    pub(crate) use adk_engine::services::maintenance;
    pub(crate) use adk_engine::services::manual_steer;
    pub(crate) use adk_engine::services::message_outbox_circuit_authority;
    pub(crate) use adk_engine::services::message_outbox_recovery;
    pub(crate) use adk_engine::services::message_outbox_recovery_support;
    pub(crate) use adk_engine::services::onboarding;
    pub(crate) use adk_engine::services::operator_connectors;
    pub(crate) use adk_engine::services::pr_summary;
    pub(crate) use adk_engine::services::provider_error_transcript;
    pub(crate) use adk_engine::services::provider_exec;
    pub(crate) use adk_engine::services::provider_runtime;
    pub(crate) use adk_engine::services::queue;
    pub(crate) use adk_engine::services::qwen;
    pub(crate) use adk_engine::services::qwen_tmux_wrapper;
    #[cfg(test)]
    pub(crate) use adk_engine::services::recovery_defer;
    pub(crate) use adk_engine::services::retrospectives;
    pub(crate) use adk_engine::services::review_decision;
    pub(crate) use adk_engine::services::routines;
    pub(crate) use adk_engine::services::running_binary;
    pub(crate) use adk_engine::services::scheduled_messages;
    pub(crate) use adk_engine::services::scheduling;
    pub(crate) use adk_engine::services::session_activity;
    pub(crate) use adk_engine::services::session_resume;
    pub(crate) use adk_engine::services::session_selector_validity;
    pub(crate) use adk_engine::services::slo;
    pub(crate) use adk_engine::services::stale_turn_reconciler;
    pub(crate) use adk_engine::services::tmux_turn_liveness;
    pub(crate) use adk_engine::services::tmux_wrapper;
    pub(crate) use adk_engine::services::tool_output_guard;
    pub(crate) use adk_engine::services::turn_cancel_finalizer;
    #[cfg(test)]
    pub(crate) use adk_engine::services::turn_cancel_queue_guard;
    pub(crate) use adk_engine::services::turn_lifecycle;
    pub(crate) use adk_engine::services::turn_orchestrator;
    pub(crate) use adk_runtime::services::agent_identity;
    pub(crate) use adk_runtime::services::agent_protocol;
    pub(crate) use adk_runtime::services::agent_recovery;
    pub(crate) use adk_runtime::services::agy_acp;
    pub(crate) use adk_runtime::services::analytics;
    pub(crate) use adk_runtime::services::channel_roles;
    pub(crate) use adk_runtime::services::claude;
    pub(crate) use adk_runtime::services::claude_command;
    pub(crate) use adk_runtime::services::claude_compact_context;
    pub(crate) use adk_runtime::services::claude_compact_trigger;
    pub(crate) use adk_runtime::services::claude_tui;
    pub(crate) use adk_runtime::services::cluster;
    pub(crate) use adk_runtime::services::codex;
    pub(crate) use adk_runtime::services::codex_tui;
    pub(crate) use adk_runtime::services::cswap;
    pub(crate) use adk_runtime::services::dcserver_singleton;
    pub(crate) use adk_runtime::services::disk_monitor;
    pub(crate) use adk_runtime::services::dispatch_gate;
    pub(crate) use adk_runtime::services::git;
    pub(crate) use adk_runtime::services::herdr_admission;
    pub(crate) use adk_runtime::services::herdr_launch;
    pub(crate) use adk_runtime::services::legacy_body_census;
    pub(crate) use adk_runtime::services::mcp_config;
    pub(crate) use adk_runtime::services::memory;
    pub(crate) use adk_runtime::services::message_outbox;
    pub(crate) use adk_runtime::services::monitoring_store;
    pub(crate) use adk_runtime::services::observability;
    pub(crate) use adk_runtime::services::opencode;
    pub(crate) use adk_runtime::services::org_catalog;
    pub(crate) use adk_runtime::services::pane_readiness;
    pub(crate) use adk_runtime::services::pipeline_override;
    pub(crate) use adk_runtime::services::pipeline_routes;
    pub(crate) use adk_runtime::services::platform;
    pub(crate) use adk_runtime::services::process;
    pub(crate) use adk_runtime::services::process_boot;
    pub(crate) use adk_runtime::services::provider;
    pub(crate) use adk_runtime::services::provider_auth;
    pub(crate) use adk_runtime::services::provider_auth_profile;
    pub(crate) use adk_runtime::services::provider_cli;
    pub(crate) use adk_runtime::services::provider_hosting;
    pub(crate) use adk_runtime::services::provider_output_guard;
    pub(crate) use adk_runtime::services::provider_teardown;
    pub(crate) use adk_runtime::services::release_source;
    pub(crate) use adk_runtime::services::remote_stub;
    pub(crate) use adk_runtime::services::resident_loops;
    pub(crate) use adk_runtime::services::session_backend;
    pub(crate) use adk_runtime::services::session_forwarding;
    pub(crate) use adk_runtime::services::session_host;
    pub(crate) use adk_runtime::services::session_identity_metadata;
    pub(crate) use adk_runtime::services::settings;
    pub(crate) use adk_runtime::services::stream_json_cli;
    pub(crate) use adk_runtime::services::task_completion_v1;
    pub(crate) use adk_runtime::services::terminal_status_formatting;
    pub(crate) use adk_runtime::services::termination_audit;
    pub(crate) use adk_runtime::services::tmux_common;
    pub(crate) use adk_runtime::services::tmux_diagnostics;
    pub(crate) use adk_runtime::services::tui_input;
    pub(crate) use adk_runtime::services::tui_o;
    pub(crate) use adk_runtime::services::tui_prompt_control;
    pub(crate) use adk_runtime::services::tui_prompt_dedupe;
    pub(crate) use adk_runtime::services::tui_turn_state;
    pub(crate) use adk_runtime::services::turn_host;
    pub(crate) use adk_runtime::services::turn_summary_line;

    pub mod discord {
        pub(crate) use adk_engine::services::discord::busy_followup_retry_store;
        pub(crate) use adk_engine::services::discord::inject_disposition;
        pub(crate) use adk_engine::services::discord::internal_api;
        use adk_engine::services::discord::recovery_known_ids;
        use adk_engine::services::discord::synthetic_headless_message_id;
        #[cfg(unix)]
        use adk_engine::services::discord::tmux_error_detect;
        pub(in crate::services::discord) use adk_runtime::domain::message_split::semantic_boundaries;
        pub(in crate::services::discord) use adk_runtime::domain::session_identity;
        pub(crate) use adk_runtime::services::discord::codex_absence;
        pub(crate) use adk_runtime::services::discord::org_schema;
        pub(crate) use adk_runtime::services::discord::replay_policy;
        pub(crate) use adk_runtime::services::discord::response_sanitizer;
        pub use adk_runtime::services::discord::runtime_store;
        pub(crate) use adk_runtime::services::discord::session_notice;
        pub(super) use adk_runtime::services::discord::session_transition;
        use adk_runtime::services::discord::tui_task_card;
        #[cfg(any(test, feature = "test-support"))]
        pub(super) use shared_data::test_fixture::make_shared_data_for_tests_with_barrier;
        #[cfg(any(test, feature = "test-support"))]
        pub(crate) use shared_data::test_fixture::{
            make_shared_data_for_tests, make_shared_data_for_tests_with_storage,
        };

        pub mod abandon_request_store;
        pub mod adk_session;
        pub mod agentdesk_config;
        pub mod answer_flush_barrier;
        pub mod bot_runtime;
        pub mod bot_settings_state;
        pub mod compact_turn_authority;
        pub mod completion_footer_metadata;
        pub mod delete_ownership;
        pub mod delivery_lease_cell;
        pub mod destructive_cancel_gate;
        pub mod discord_io;
        pub mod dispatch_policy;
        #[cfg(test)]
        #[path = "mod_tests/followup_retry_requeue_tests.rs"]
        pub mod followup_retry_requeue_tests;
        pub mod footer_retirement;
        pub mod footer_view_reconciler;
        pub mod formatting;
        pub mod gateway;
        pub mod gateway_queue_owner;
        pub mod gateway_tenure;
        #[cfg(test)]
        #[path = "mod_tests/global_active_counter_tests.rs"]
        pub mod global_active_counter_tests;
        #[cfg(any(unix, test))]
        pub mod herdr_owner_port;
        #[cfg(unix)]
        pub mod herdr_terminate;
        pub mod host_defer_gate;
        pub mod host_key_derivation;
        pub mod host_liveness;
        pub mod host_teardown_gate;
        pub mod http;
        pub mod id_bridge;
        #[cfg(test)]
        #[path = "mod_tests/idle_cleanup_selector_tests.rs"]
        pub mod idle_cleanup_selector_tests;
        #[cfg(test)]
        #[path = "mod_tests/idle_queue_background_supersede_tests.rs"]
        pub mod idle_queue_background_supersede_tests;
        pub mod idle_relay_drift;
        pub mod inflight;
        pub mod jsonl_watcher;
        #[cfg(test)]
        pub mod krx_claude_tests;
        #[cfg(all(test, unix))]
        pub mod krx_claude_unix_tests;
        #[cfg(test)]
        pub mod krx_config_tests;
        pub mod krx_session_host_test_host;
        pub mod krx_tui_o_test_host;
        #[cfg(test)]
        #[path = "mod_tests/last_message_checkpoint_tests.rs"]
        pub mod last_message_checkpoint_tests;
        pub mod live_bridge;
        pub mod mailbox_finish;
        pub mod mailbox_ops;
        pub mod mailbox_probe;
        pub mod mailbox_stop;
        pub mod metrics;
        pub mod outbound;
        pub mod placeholder_cleanup;
        pub mod placeholder_controller;
        pub mod placeholder_live_events;
        pub mod placeholder_sweeper;
        pub mod prompt_builder;
        pub mod queue_dispatch;
        pub mod queue_exit;
        #[cfg(test)]
        #[path = "mod_tests/queue_exit_feedback_reconciler_tests.rs"]
        pub mod queue_exit_feedback_reconciler_tests;
        pub mod queue_io;
        pub mod queue_marker;
        pub mod queue_overflow_dlq;
        pub mod queue_reactions;
        #[cfg(test)]
        #[path = "mod_tests/queued_placeholder_cluster_characterization_tests.rs"]
        pub mod queued_placeholder_cluster_characterization_tests;
        pub mod queued_placeholders_store;
        pub mod reaction_lifecycle;
        pub mod readopted_mailbox_ledger;
        pub mod receipt_settle;
        pub mod recovery_engine;
        pub mod recovery_paths;
        pub mod relay_coord;
        pub mod relay_health;
        pub mod relay_owner_observability;
        pub mod replace_outcome_policy;
        pub mod routine_presentation;
        pub mod scheduled_turn;
        pub mod session_banner;
        pub mod session_canonical_identity;
        pub mod session_idle_cleanup;
        pub mod session_locator;
        pub mod session_runtime;
        pub mod session_status_hook;
        pub mod settings;
        pub mod shared_data;
        pub mod shared_state;
        pub mod single_message_panel;
        pub mod skills_scan;
        #[cfg(unix)]
        pub mod standby_relay;
        pub mod status_panel_orphan_store;
        pub mod status_panel_singleton_store;
        pub mod streaming_finalizer;
        pub mod task_notification_delivery;
        pub mod task_supervisor;
        pub mod terminal_delivery_custody;
        #[cfg(any(test, feature = "test-support"))]
        pub mod test_fixtures;
        #[cfg(unix)]
        pub mod tmux;
        #[cfg(unix)]
        pub mod tmux_lifecycle;
        #[cfg(unix)]
        pub mod tmux_overload_retry;
        #[cfg(unix)]
        pub mod tmux_restart_handoff;
        pub mod tmux_watcher_registry;
        pub mod tui_direct_abort_marker;
        pub mod tui_direct_pending_start;
        pub mod turn_bridge;
        pub mod turn_completion_events;
        pub mod turn_end_summary;
        pub mod turn_end_wip_warning;
        #[allow(clippy::too_many_arguments)]
        pub mod turn_finalizer;
        pub mod turn_presence;
        pub mod turn_view_reconciler;
        #[path = "watchers/lifecycle_decision.rs"]
        pub mod watcher_lifecycle_decision;
        pub mod zombie_foreground_release;

        use crate::services::agent_protocol::{DEFAULT_ALLOWED_TOOLS, StreamMessage};
        use crate::services::claude;
        #[cfg(test)]
        pub(crate) use crate::services::dispatches::thread_archive_defer::should_defer_thread_archive_pg;
        use crate::services::engine_runtime::EngineRuntime;
        pub(super) use crate::services::engine_runtime::session::CoreState;
        use crate::services::provider::{CancelToken, ProviderKind, ReadOutputResult};
        use crate::services::turn_orchestrator::ChannelMailboxHandle;
        use crate::services::turn_orchestrator::HasPendingSoftQueueResult;
        pub(crate) use crate::services::turn_orchestrator::HeadlessTurnStartError;
        #[cfg(test)]
        use crate::services::turn_orchestrator::QueuePersistenceContext;
        pub(crate) use crate::services::turn_orchestrator::has_soft_intervention_at;
        use crate::services::turn_orchestrator::{
            ActiveTurnKind, CancelActiveTurnResult, CancelQueuedMessageResult,
            ChannelMailboxSnapshot, FinishTurnResult, HydratePendingQueueResult,
            PENDING_USER_DISPATCH_LEASE_ORPHAN_AFTER, QueueExitEvent, QueueExitKind,
            RecoveryKickoffResult, VALVE_CLEARED_DISPATCH_MARKER_GRACE,
            load_channel_pending_dispatch_marker, load_pending_dispatch_markers,
            load_pending_queues, warn_legacy_pending_queue_files,
        };
        pub(super) use crate::services::turn_orchestrator::{
            ChannelMailboxRegistry, Intervention, InterventionMode, PendingQueueItem,
        };
        use crate::ui::ai_screen::{self, HistoryItem, HistoryType};
        use adk_session::{
            build_adk_session_key, derive_adk_session_info, lookup_pending_dispatch_for_thread,
            parse_dispatch_id,
        };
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
        pub(crate) use bot_runtime::clear_inflight_state_for_channel;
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
        use bot_settings_state::CHANNEL_ROSTER_MAX_USERS;
        pub(super) use bot_settings_state::DiscordBotSettings;
        pub(super) use bot_settings_state::ModelPickerPendingState;
        pub(super) use bot_settings_state::UserRecord;
        pub(in crate::services) use compact_turn_authority::ManagedCompactTurnIdentity;
        use compact_turn_authority::compact_eligible_turn_source;
        pub(in crate::services::discord) use delivery_lease_cell::{
            DELIVERY_LEASE_DEADLINE_MS, DELIVERY_LEASE_HEARTBEAT_MS, DeliveryLeaseCell,
            DeliveryLeaseHeartbeat, LeaseHolder, LeaseOutcome, LeaseSnapshot, lease_now_ms,
        };
        use discord_io::{check_auth, check_owner, rate_limit_wait, try_handle_pending_dm_reply};
        pub use discord_io::{
            retry_failed_dm_notifications, send_file_to_channel, send_message_to_channel,
            send_message_to_user,
        };
        pub(in crate::services::discord) use dispatch_policy::{
            is_allowed_turn_sender, prepend_monitor_auto_turn_origin, resolve_announce_bot_user_id,
            should_phase2_recover_message, stale_dispatch_turn_for_queued_intervention,
            stale_dispatch_turn_for_text, strip_monitor_auto_turn_origin,
        };
        use formatting::{
            format_for_discord, format_tool_input, send_long_message_raw, truncate_str,
        };
        #[cfg(any(unix, test))]
        pub(crate) use herdr_owner_port::HERDR_OWNER_PORT;
        use inflight::InflightTurnState;
        #[cfg(test)]
        pub(crate) use inflight::lock_inflight_state_path;
        pub(crate) use inflight::open_tui_thread_hints;
        #[cfg(test)]
        pub(crate) use inflight::read_only_owner_snapshot::{
            CodexEpisodeOwnerSnapshot, codex_episode_snapshot, save_actual_episode_for_tests,
        };
        #[cfg(test)]
        use inflight::save_inflight_state;
        pub(crate) use inflight::{clear_inflight_state, fence_custody_notice, policy_op};
        pub(crate) use inflight::{install_codex_absence_reader, install_engine_probes};
        #[cfg(test)]
        pub(in crate::services::discord) use mailbox_finish::mailbox_finish_cancelled_turn;
        pub(in crate::services::discord) use mailbox_finish::{
            MailboxLookup, mailbox_clear_channel, mailbox_clear_recovery_marker,
            mailbox_finish_cancelled_turn_on, mailbox_finish_judged_turn, mailbox_finish_turn,
            mailbox_finish_turn_if_matches, mailbox_finish_turn_if_matches_episode_started_before,
            unavailable_finish_turn_result,
        };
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
        #[cfg(unix)]
        pub(in crate::services::discord) use mailbox_probe::{
            mailbox_blocks_session_idle_commit, mailbox_has_active_turn_or_unreachable,
        };
        pub(in crate::services::discord) use mailbox_probe::{
            mailbox_has_active_turn, mailbox_has_blocking_active_turn,
            mailbox_has_blocking_active_turn_or_unreachable,
        };
        use mailbox_stop::mailbox_cancel_active_turn;
        use placeholder_controller::queued_card_gate::{
            self, QueuedCardDisposition, QueuedCardTeardown,
        };
        use poise::serenity_prelude as serenity;
        pub(in crate::services::discord) use prompt_builder::load_channel_recent_context;
        pub(crate) use prompt_builder::{DispatchProfile, PromptProfiles};
        use prompt_builder::{RecoveryContextManifestInput, build_system_prompt_with_manifest};
        pub(in crate::services::discord) use queue_dispatch::MailboxEnqueueOutcome;
        #[cfg(test)]
        pub(in crate::services::discord) use queue_dispatch::busy_followup_retry::requeue_inflight_for_followup_retry as mailbox_requeue_inflight_for_followup_retry;
        use queue_dispatch::kickoff::{
            kickoff_idle_queue_channel, kickoff_idle_queues, kickoff_idle_queues_with_deps,
        };
        #[cfg(test)]
        use queue_dispatch::mailbox_take_next_soft_intervention;
        use queue_dispatch::persistence_context as queue_persistence_context;
        use queue_dispatch::{
            AutomaticQueueProgression, MailboxTakeNextSoftOutcome,
            automatic_progression as automatic_queue_progression,
            mailbox_abandon_unclaimed_dispatch_after_success, mailbox_requeue_intervention_front,
            mailbox_restore_dequeued_head, mailbox_take_next_automatic_intervention,
        };
        use queue_exit::QueueExitPendingPlaceholderDeleter;
        use queue_exit::QueueExitVisibleCard;
        use queue_exit::apply_queue_exit_feedback;
        pub(in crate::services::discord) use queue_exit::drain_pending_queue_exit_placeholder_clears;
        pub(in crate::services::discord) use queue_exit::drain_pending_queue_exit_placeholder_clears_with;
        pub(in crate::services::discord) use queue_exit::enqueue_internal_followup;
        use queue_exit::queue_exit_card_body;
        #[cfg(test)]
        use queue_exit::queue_exit_drain_queued_placeholders;
        pub(in crate::services::discord) use queue_exit::queue_exit_feedback_emoji;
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
        use queue_io::mailbox_recovery_kickoff;
        pub(in crate::services::discord) use queue_io::{
            arm_slow_idle_queue_backstop_if_queue_nonempty, schedule_deferred_idle_queue_kickoff,
            schedule_deferred_idle_queue_kickoff_immediate,
            spawn_turn_completion_idle_queue_listener,
        };
        pub(crate) use receipt_settle::settle_v2_drops;
        pub(in crate::services::discord) use recovery_engine as recovery;
        pub(crate) use recovery_engine::CapturedReadyDeliveryCommit;
        #[cfg(unix)]
        pub(crate) use recovery_engine::herdr_reader::local_reconnect_health as herdr_reconnect_health;
        use recovery_engine::restore_inflight_turns;
        #[cfg(test)]
        pub(crate) use recovery_engine::{
            codex_rebind_spawn_for_tests, codex_restart_output_for_tests,
        };
        pub(in crate::services::discord) use recovery_known_ids::{
            RecoveryKnownIdArm, queued_message_ids, recovery_known_arms_and_ids,
        };
        #[allow(unused_imports)]
        pub(in crate::services) use relay_coord::TmuxRelayCoord;
        use serenity::{ChannelId, MessageId, UserId};
        #[cfg(test)]
        use session_idle_cleanup::mark_session_disconnected_for_idle_cleanup;
        use session_idle_cleanup::maybe_cleanup_sessions;
        #[cfg(test)]
        pub(crate) use session_notice::input_notice::input_notice_content;
        #[cfg(test)]
        pub(crate) use session_runtime::resume_launch_state_for_tests;
        use session_runtime::{
            DiscordSession, RuntimeChannelBindingStatus, WorktreeInfo, auto_restore_session,
            auto_restore_session_force, auto_restore_session_with_dm_hint,
            bootstrap_thread_session, create_git_worktree, detect_worktree_conflict,
            provider_handles_channel, rebind_channel_session, resolve_channel_category,
            resolve_is_dm_channel, resolve_reusable_worktree,
            resolve_runtime_channel_binding_status, resolve_thread_parent,
            select_restored_session_path, synthetic_thread_channel_name,
            validate_live_channel_routing, validate_live_channel_routing_with_dm_hint,
        };
        use session_status_hook::{
            post_canonical as post_adk_session_status_with_canonical_identity,
            post_channel_turn as post_adk_session_status_for_channel,
            post_legacy as post_adk_session_status,
        };
        pub(crate) use settings::resolve_role_binding as resolve_channel_role_binding;
        use settings::{
            RoleBinding, channel_upload_dir, cleanup_old_uploads, load_bot_settings,
            load_last_session_path, resolve_role_binding,
            validate_bot_channel_routing_with_provider_channel,
        };
        pub use settings::{
            load_discord_bot_launch_configs, resolve_discord_bot_provider,
            resolve_discord_token_by_hash,
        };
        pub(crate) use shared_data::SharedData;
        pub(in crate::services) use shared_state::DispatchRoutingState;
        pub(in crate::services) use shared_state::RestartLifecycle;
        pub(in crate::services) use shared_state::SessionOverrideState;
        pub(in crate::services::discord) use shared_state::{
            PlaceholderState, PolicyRuntime, QueuedPlaceholderState, RuntimeHttpCache,
        };
        pub(super) use skills_scan::scan_skills;
        use skills_scan::skill_dir_fingerprint_with_projects;
        use std::collections::HashMap;
        use std::fs;
        use std::path::Path;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::mpsc;
        use std::time::{Duration, Instant};
        #[cfg(test)]
        pub(in crate::services::discord) use synthetic_headless_message_id::SYNTHETIC_HEADLESS_MESSAGE_ID_FLOOR;
        pub(in crate::services::discord) use synthetic_headless_message_id::is_synthetic_headless_message_id_raw;
        pub(in crate::services::discord) use synthetic_headless_message_id::{
            INTERNAL_MESSAGE_ID_START, is_internal_message_id,
        };
        #[cfg(all(unix, any(test, feature = "test-support")))]
        pub(crate) use test_fixtures::{
            RestGuardForTest, claim_cross_channel_tmux_watcher_for_high_risk_test,
            gateway_context_for_test, input_mailbox_for_test, input_queue_path_for_test,
            ready_gateway_for_test, rest_for_test, revoke_notice_author_for_test,
        };
        #[cfg(any(test, feature = "test-support"))]
        pub(crate) use test_fixtures::{
            register_resume_watcher_for_tests, resume_owner_channel_for_tests,
        };
        #[cfg(all(test, unix))]
        pub(crate) use tmux::commit_codex_watcher_restore_for_tests;
        #[cfg(all(test, unix))]
        pub(crate) use tmux::commit_codex_watcher_restore_to_empty_registry_for_tests;
        #[cfg(all(test, unix))]
        pub(crate) use tmux::first_terminal_plan;
        #[cfg(unix)]
        use tmux::restore_tmux_watchers;
        #[cfg(all(test, unix))]
        pub(crate) use tmux::tmux_output_stream::{
            codex_native_read_for_tests, codex_source_witness_present_for_tests,
        };
        #[allow(unused_imports)]
        pub(in crate::services::discord) use tmux_watcher_registry::{
            TMUX_WATCHER_STALE_HEARTBEAT_MS, TmuxWatcherBinding, TmuxWatcherHandle,
            TmuxWatcherRegistry, TmuxWatcherRegistryGuard, lock_tmux_watcher_registry,
            tmux_watcher_now_ms,
        };
        use tokio::sync::Mutex;
        #[cfg(any(unix, test))]
        pub(crate) use tui_direct_pending_start::turn_retirement::claude::note_ended as note_takeover_ended;
        #[cfg(any(test, feature = "test-support"))]
        pub use tui_direct_pending_start::turn_retirement::claude::{
            confirmed_now as claude_takeover_confirmed_now,
            test_support::seed_takeover as seed_claude_takeover,
        };
        use turn_bridge::{TurnBridgeContext, spawn_turn_bridge, tmux_runtime_paths};
        pub(in crate::services::discord) use {
            crate::services::engine_runtime::relay_state::lease::DeliveryLeaseKey,
            relay_health::{RelayFrontierMutationGuard, RelayFrontierToken},
        };
    }
}

// Marks this binary's test process before libtest starts threads, as the parent does for its own.
#[cfg(test)]
#[path = "config/runtime_root_guard/test_process.rs"]
mod test_process;
