//! Discord delivery and session relay crate, built from the files in place; the parent re-exports each module.
#![recursion_limit = "256"]
#![deny(clippy::drop_non_drop)]
#![deny(clippy::await_holding_lock)]
#![deny(clippy::mistyped_literal_suffixes)]
#![deny(clippy::correctness)]
// The parent's crate-wide style/complexity debt list, carried with the modules it covered.
#![allow(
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
    clippy::print_literal,
    clippy::ptr_arg,
    clippy::question_mark,
    clippy::redundant_closure,
    clippy::redundant_guards,
    clippy::redundant_locals,
    clippy::redundant_pattern_matching,
    clippy::single_char_add_str,
    clippy::single_match,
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

pub(crate) use adk_engine::ui;
pub(crate) use adk_runtime::config;
pub(crate) use adk_runtime::config_live_reload;
pub(crate) use adk_runtime::credential;
pub(crate) use adk_runtime::db;
pub(crate) use adk_runtime::domain;
pub(crate) use adk_runtime::logging;
pub(crate) use adk_runtime::runtime_layout;
pub(crate) use adk_runtime::utils;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use adk_test_support::test_support;

#[cfg(any(test, feature = "test-support"))]
pub use adk_runtime::config::test_env::panic_probe as test_env_panic_probe;

#[macro_use]
mod enum_label_macros;

pub mod services {
    pub(crate) use adk_engine::services::agent_channels;
    pub(crate) use adk_engine::services::agents;
    pub(crate) use adk_engine::services::api_friction;
    #[cfg(any(test, feature = "test-support"))]
    pub use adk_engine::services::discord_config_audit;
    pub(crate) use adk_engine::services::discord_dm_reply_store;
    pub(crate) use adk_engine::services::dispatched_sessions;
    #[cfg(any(test, feature = "test-support"))]
    pub use adk_engine::services::hang_forensics;
    pub(crate) use adk_engine::services::imsg_reply;
    pub(crate) use adk_engine::services::maintenance;
    pub(crate) use adk_engine::services::message_outbox_circuit_authority;
    pub(crate) use adk_engine::services::queue;
    #[cfg(any(test, feature = "test-support"))]
    pub use adk_engine::services::session_activity;
    pub(crate) use adk_engine::services::stale_turn_reconciler;
    pub(crate) use adk_engine::services::tmux_turn_liveness;
    pub(crate) use adk_engine::services::tool_output_guard;
    #[cfg(any(test, feature = "test-support"))]
    pub use adk_engine::services::turn_lifecycle;
    pub(crate) use adk_engine::services::turn_orchestrator;
    pub(crate) use adk_runtime::services::agent_identity;
    pub(crate) use adk_runtime::services::agent_protocol;
    pub(crate) use adk_runtime::services::agent_recovery;
    pub(crate) use adk_runtime::services::agy_acp;
    pub(crate) use adk_runtime::services::channel_roles;
    pub(crate) use adk_runtime::services::claude;
    #[cfg(any(test, feature = "test-support"))]
    pub use adk_runtime::services::claude_command;
    pub(crate) use adk_runtime::services::claude_compact_context;
    pub(crate) use adk_runtime::services::claude_compact_trigger;
    pub(crate) use adk_runtime::services::claude_tui;
    pub(crate) use adk_runtime::services::cluster;
    pub(crate) use adk_runtime::services::codex;
    pub(crate) use adk_runtime::services::codex_tui;
    pub(crate) use adk_runtime::services::git;
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) use adk_runtime::services::herdr_admission;
    pub(crate) use adk_runtime::services::herdr_launch;
    pub(crate) use adk_runtime::services::memory;
    pub(crate) use adk_runtime::services::message_outbox;
    pub(crate) use adk_runtime::services::monitoring_store;
    pub(crate) use adk_runtime::services::observability;
    pub(crate) use adk_runtime::services::pane_readiness;
    pub(crate) use adk_runtime::services::platform;
    pub(crate) use adk_runtime::services::process;
    pub(crate) use adk_runtime::services::provider;
    pub(crate) mod provider_stream;
    #[cfg(any(test, feature = "test-support"))]
    pub use adk_runtime::services::provider_auth_profile;
    #[cfg(any(test, feature = "test-support"))]
    pub use adk_runtime::services::provider_cli;
    pub(crate) use adk_runtime::services::provider_hosting;
    pub(crate) use adk_runtime::services::provider_output_guard;
    #[cfg(any(test, feature = "test-support"))]
    pub use adk_runtime::services::provider_teardown;
    pub(crate) use adk_runtime::services::session_backend;
    pub(crate) use adk_runtime::services::session_host;
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) use adk_runtime::services::session_identity_metadata;
    pub(crate) use adk_runtime::services::settings;
    #[cfg(any(test, feature = "test-support"))]
    pub use adk_runtime::services::stream_json_cli;
    pub(crate) use adk_runtime::services::terminal_status_formatting;
    pub(crate) use adk_runtime::services::termination_audit;
    pub(crate) use adk_runtime::services::tmux_common;
    pub(crate) use adk_runtime::services::tmux_diagnostics;
    pub(crate) use adk_runtime::services::tui_input;
    #[cfg(any(test, feature = "test-support"))]
    pub use adk_runtime::services::tui_prompt_control;
    pub(crate) use adk_runtime::services::tui_prompt_dedupe;
    pub(crate) use adk_runtime::services::tui_turn_state;
    pub(crate) use adk_runtime::services::turn_host;
    pub(crate) use adk_runtime::services::turn_summary_line;
    // A module rather than a re-export so the child re-runs sit beside the tests they start.
    pub(crate) mod tui_o {
        pub(crate) mod cutover {
            pub(crate) use adk_runtime::services::tui_o::cutover::*;
            #[cfg(all(test, unix))]
            mod child_funnel_tests;
        }
        pub(crate) use adk_runtime::services::tui_o::*;
    }

    pub mod discord {
        pub(crate) use adk_engine::services::discord::busy_followup_retry_store;
        pub(crate) use adk_engine::services::discord::health;
        use adk_engine::services::discord::health::relay_state::lease::LeaseToken;
        pub(crate) use adk_engine::services::discord::inject_disposition;
        pub(crate) use adk_engine::services::discord::internal_api;
        use adk_engine::services::discord::recovery_known_ids;
        use adk_engine::services::discord::synthetic_headless_message_id;
        use adk_engine::services::discord::tmux_error_detect;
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
        pub use shared_data::test_fixture::{
            make_shared_data_for_tests, make_shared_data_for_tests_with_storage,
        };

        pub mod a2ui;
        pub mod abandon_request_store;
        pub mod adk_session;
        pub mod agentdesk_config;
        pub mod announce_audit;
        pub mod answer_flush_barrier;
        pub mod bot_runtime;
        pub mod bot_settings_state;
        pub mod channel_effects;
        pub mod compact_turn_authority;
        pub mod completion_footer_metadata;
        pub mod delete_ownership;
        pub mod delivery_lease_cell;
        pub mod destructive_cancel_gate;
        pub mod discord_io;
        #[cfg(unix)]
        #[path = "execution_identity.rs"]
        pub mod execution_identity;
        #[path = "../turn_orchestrator/followup/mod.rs"]
        pub mod followup;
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
        #[cfg(any(unix, test, feature = "test-support"))]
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
        mod provider_quota_source;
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
        pub mod semantic_boundaries;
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
        pub mod status_panel_orphan_store;
        pub mod status_panel_singleton_store;
        pub mod task_notification_delivery;
        pub mod task_supervisor;
        pub mod terminal_delivery_custody;
        #[cfg(any(test, feature = "test-support"))]
        pub mod test_fixtures;
        #[cfg(unix)]
        pub mod tmux;
        #[cfg(unix)]
        pub mod tmux_overload_retry;
        #[cfg(unix)]
        pub mod tmux_restart_handoff;
        pub mod tmux_watcher_registry;
        pub mod tui_direct_abort_marker;
        pub mod tui_direct_pending_start;
        pub mod turn_admission;
        pub mod turn_bridge;
        pub mod turn_completion_events;
        pub mod turn_context;
        pub mod turn_end_summary;
        pub mod turn_end_wip_warning;
        #[allow(clippy::too_many_arguments)]
        pub mod turn_finalizer;
        pub mod turn_presence;
        pub mod turn_stop;
        pub mod turn_view_reconciler;
        #[path = "watchers/lifecycle_decision.rs"]
        pub mod watcher_lifecycle_decision;
        pub mod zombie_foreground_release;

        use crate::services::agent_protocol::{DEFAULT_ALLOWED_TOOLS, StreamMessage};
        use crate::services::discord::health::state::EngineRuntime;
        #[cfg(any(test, feature = "test-support"))]
        pub(super) use crate::services::discord::health::state::session::CoreState;
        use crate::services::provider::{CancelToken, ProviderKind, ReadOutputResult};
        use crate::services::turn_orchestrator::ChannelMailboxHandle;
        #[cfg(any(test, feature = "test-support"))]
        pub(super) use crate::services::turn_orchestrator::ChannelMailboxRegistry;
        use crate::services::turn_orchestrator::HasPendingSoftQueueResult;
        #[cfg(any(test, feature = "test-support"))]
        pub use crate::services::turn_orchestrator::load_pending_queues;
        use crate::services::turn_orchestrator::{
            ActiveTurnKind, CancelActiveTurnResult, CancelQueuedMessageResult,
            ChannelMailboxSnapshot, HydratePendingQueueResult,
            PENDING_USER_DISPATCH_LEASE_ORPHAN_AFTER, QueueExitEvent, QueueExitKind,
            RecoveryKickoffResult, VALVE_CLEARED_DISPATCH_MARKER_GRACE,
            load_channel_pending_dispatch_marker,
        };
        pub(super) use crate::services::turn_orchestrator::{Intervention, InterventionMode};
        #[cfg(any(test, feature = "test-support"))]
        pub use crate::ui::ai_screen::{HistoryItem, HistoryType};
        use adk_session::{build_adk_session_key, derive_adk_session_info, parse_dispatch_id};
        pub(super) use bot_runtime::Data;
        pub(super) use bot_runtime::Error;
        pub(super) use bot_runtime::IdleQueueKickoffChannelOutcome;
        #[cfg(any(test, feature = "test-support"))]
        pub use bot_runtime::advance_last_message_checkpoint;
        #[cfg(any(test, feature = "test-support"))]
        pub use bot_runtime::check_deferred_restart;
        #[cfg(any(test, feature = "test-support"))]
        pub use bot_runtime::increment_counter;
        pub(in crate::services::discord) use bot_runtime::increment_global_active;
        #[cfg(all(any(test, feature = "test-support"), target_os = "linux"))]
        pub use bot_runtime::mark_reconcile_complete_for_test;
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
            DELIVERY_LEASE_DEADLINE_MS, DeliveryLeaseCell, DeliveryLeaseHeartbeat, LeaseHolder,
            LeaseOutcome, LeaseSnapshot, lease_now_ms,
        };
        use discord_io::rate_limit_wait;
        pub use discord_io::{
            retry_failed_dm_notifications, send_file_to_channel, send_message_to_channel,
            send_message_to_user,
        };
        use formatting::{
            format_for_discord, format_tool_input, send_long_message_raw, truncate_str,
        };
        #[cfg(any(unix, test, feature = "test-support"))]
        pub(crate) use herdr_owner_port::HERDR_OWNER_PORT;
        use inflight::InflightTurnState;
        #[cfg(any(test, feature = "test-support"))]
        pub(crate) use inflight::install_codex_absence_reader;
        #[cfg(any(test, feature = "test-support"))]
        pub use inflight::read_only_owner_snapshot::{
            CodexEpisodeOwnerSnapshot, codex_episode_snapshot, save_actual_episode_for_tests,
        };
        #[cfg(any(test, feature = "test-support"))]
        pub use inflight::save_inflight_state;
        #[cfg(any(test, feature = "test-support"))]
        pub use mailbox_finish::{mailbox_clear_channel, mailbox_finish_judged_turn};
        pub(in crate::services::discord) use mailbox_finish::{
            mailbox_clear_recovery_marker, mailbox_finish_turn, mailbox_finish_turn_if_matches,
            mailbox_finish_turn_if_matches_episode_started_before,
        };
        use mailbox_ops::cleanup_retry_inflight_blocks_idle_kickoff;
        use mailbox_ops::ensure_cancel_token_bound_from_inflight_state;
        use mailbox_ops::idle_queue_channel_has_kickable_backlog;
        use mailbox_ops::idle_queue_snapshot_has_kickable_backlog;
        use mailbox_ops::idle_queue_snapshot_has_pending_or_marker_backlog;
        use mailbox_ops::idle_queue_take_next_soft_if_ready;
        use mailbox_ops::infer_inflight_tmux_session_for_channel;
        pub(in crate::services::discord) use mailbox_ops::mailbox_abandon_pending_dispatch;
        use mailbox_ops::mailbox_enqueue_intervention;
        use mailbox_ops::mailbox_snapshot;
        #[cfg(any(test, feature = "test-support"))]
        use mailbox_ops::mailbox_try_start_turn;
        use mailbox_ops::mailbox_try_start_turn_kinded;
        use mailbox_ops::maybe_schedule_catch_up_retry_after_queue_drain;
        pub(crate) use mailbox_ops::record_turn_stop_tombstone;
        pub(in crate::services::discord) use mailbox_probe::mailbox_has_blocking_active_turn;
        #[cfg(unix)]
        pub(in crate::services::discord) use mailbox_probe::{
            mailbox_blocks_session_idle_commit, mailbox_has_active_turn_or_unreachable,
        };
        use placeholder_controller::queued_card_gate::{
            self, QueuedCardDisposition, QueuedCardTeardown,
        };
        use poise::serenity_prelude as serenity;
        pub(crate) use prompt_builder::DispatchProfile;
        pub(in crate::services::discord) use queue_dispatch::MailboxEnqueueOutcome;
        #[cfg(any(test, feature = "test-support"))]
        pub use queue_dispatch::busy_followup_retry::requeue_inflight_for_followup_retry as mailbox_requeue_inflight_for_followup_retry;
        use queue_dispatch::kickoff::{kickoff_idle_queue_channel, kickoff_idle_queues_with_deps};
        #[cfg(unix)]
        struct ClosedEpisodeRelease {
            channel: ChannelId,
            mailbox: ChannelMailboxHandle,
            actor: Arc<CancelToken>,
            nonce: String,
            message: u64,
            before: std::time::Instant,
            input: String,
            front: Option<(Option<String>, u64, u64)>,
            apply: Box<dyn FnOnce() -> Result<(), String> + Send>,
        }

        #[cfg(unix)]
        impl SharedData {
            async fn closed_episode_release(
                self: &Arc<Self>,
                release: ClosedEpisodeRelease,
            ) -> bool {
                let runtime = self.clone();
                let actor = release.actor.clone();
                let persistence =
                    queue_persistence_context(self, &ProviderKind::Claude, release.channel);
                let commit =
                    crate::services::turn_orchestrator::ReleaseCommit::VerifiedClosedEpisode {
                        input: release.input,
                        front: release.front,
                        apply: release.apply,
                        released: Box::new(move || {
                            actor.mark_completion_cleanup();
                            saturating_decrement_global_active(&runtime);
                        }),
                    };
                let result = release
                    .mailbox
                    .release_turn_lease_if_matches(
                        release.actor,
                        serenity::MessageId::new(release.message),
                        release.nonce,
                        release.before,
                        persistence,
                        Some(commit),
                    )
                    .await;
                if result.removed_token.is_none() {
                    return false;
                }
                release.mailbox.recovery_done().mark_done();
                true
            }
        }

        use queue_dispatch::persistence_context as queue_persistence_context;
        use queue_dispatch::{
            AutomaticQueueProgression, MailboxTakeNextSoftOutcome,
            automatic_progression as automatic_queue_progression,
            mailbox_abandon_unclaimed_dispatch_after_success, mailbox_restore_dequeued_head,
        };
        use queue_exit::QueueExitPendingPlaceholderDeleter;
        use queue_exit::QueueExitVisibleCard;
        use queue_exit::apply_queue_exit_feedback;
        pub(in crate::services::discord) use queue_exit::enqueue_internal_followup;
        use queue_exit::queue_exit_card_body;
        #[cfg(any(test, feature = "test-support"))]
        pub use queue_exit::queue_exit_feedback_emoji;
        pub(crate) use queue_io::decision_drain;
        #[cfg(all(any(test, feature = "test-support"), unix))]
        pub use queue_io::input_owner::claude_handoff::observe_busy as observe_owned_claude_busy_for_test;
        use queue_io::mailbox_recovery_kickoff;
        pub(in crate::services::discord) use queue_io::{
            arm_slow_idle_queue_backstop_if_queue_nonempty, schedule_deferred_idle_queue_kickoff,
            schedule_deferred_idle_queue_kickoff_immediate,
        };
        pub(crate) use receipt_settle::settle_v2_drops;
        pub(in crate::services::discord) use recovery_engine as recovery;
        pub(crate) use recovery_engine::CapturedReadyDeliveryCommit;
        pub(in crate::services::discord) use recovery_known_ids::queued_message_ids;
        #[allow(unused_imports)]
        pub(in crate::services) use relay_coord::TmuxRelayCoord;
        use serenity::{ChannelId, MessageId, UserId};
        #[cfg(any(test, feature = "test-support"))]
        pub use session_idle_cleanup::test_support::mark_session_disconnected_for_idle_cleanup;
        #[cfg(any(test, feature = "test-support"))]
        pub use session_notice::input_notice::input_notice_content;
        use session_runtime::{
            DiscordSession, WorktreeInfo, resolve_thread_parent, select_restored_session_path,
            validate_live_channel_routing,
        };
        use session_status_hook::{
            post_canonical as post_adk_session_status_with_canonical_identity,
            post_legacy as post_adk_session_status,
        };
        pub(crate) use settings::resolve_role_binding as resolve_channel_role_binding;
        use settings::{
            RoleBinding, load_last_session_path_async,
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
            PlaceholderState, QueuedPlaceholderState, RuntimeHttpCache,
        };
        pub(super) use skills_scan::scan_skills;
        use std::collections::HashMap;
        #[cfg(any(test, feature = "test-support"))]
        use std::fs;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::mpsc;
        use std::time::{Duration, Instant};
        pub(in crate::services::discord) use synthetic_headless_message_id::INTERNAL_MESSAGE_ID_START;
        #[cfg(any(test, feature = "test-support"))]
        pub use synthetic_headless_message_id::SYNTHETIC_HEADLESS_MESSAGE_ID_FLOOR;
        pub(in crate::services::discord) use synthetic_headless_message_id::is_synthetic_headless_message_id_raw;
        #[cfg(any(test, feature = "test-support"))]
        pub(crate) use test_fixtures::register_resume_watcher_for_tests;
        #[cfg(all(any(test, feature = "test-support"), unix))]
        pub use tmux::first_terminal_plan;
        #[allow(unused_imports)]
        pub(in crate::services::discord) use tmux_watcher_registry::{
            TMUX_WATCHER_STALE_HEARTBEAT_MS, TmuxWatcherBinding, TmuxWatcherHandle,
            TmuxWatcherRegistry, TmuxWatcherRegistryGuard, lock_tmux_watcher_registry,
            tmux_watcher_now_ms,
        };
        #[cfg(any(unix, test, feature = "test-support"))]
        pub(crate) use tui_direct_pending_start::turn_retirement::claude::note_ended as note_takeover_ended;
        #[cfg(any(test, feature = "test-support"))]
        pub use tui_direct_pending_start::turn_retirement::claude::{
            confirmed_now as claude_takeover_confirmed_now,
            test_support::seed_takeover as seed_claude_takeover,
        };
        pub(in crate::services::discord) use turn_admission::prepend_monitor_auto_turn_origin;
        use turn_bridge::spawn_turn_bridge;
        use turn_context::TurnBridgeContext;
        use turn_stop::tmux_runtime_paths;
        pub(in crate::services::discord) use {
            crate::services::discord::health::relay_state::lease::DeliveryLeaseKey,
            relay_health::RelayFrontierMutationGuard,
        };
    }
}

// Marks this binary's test process before libtest starts threads, as the parent does for its own.
#[cfg(test)]
#[path = "config/runtime_root_guard/test_process.rs"]
mod test_process;
