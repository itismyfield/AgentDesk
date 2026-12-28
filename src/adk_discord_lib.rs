#![recursion_limit = "256"]
#![deny(clippy::drop_non_drop)]
#![deny(clippy::await_holding_lock)]
#![deny(clippy::mistyped_literal_suffixes)]
#![deny(clippy::correctness)]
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

pub(crate) use adk_engine::{app_state, ui};
pub(crate) use adk_runtime::config;
pub(crate) use adk_runtime::config_live_reload;
pub(crate) use adk_runtime::db;
pub(crate) use adk_runtime::domain;
#[cfg(test)]
pub(crate) use adk_runtime::eventbus;
pub(crate) use adk_runtime::logging;
pub(crate) use adk_runtime::runtime_layout;
pub(crate) use adk_runtime::utils;
pub(crate) use adk_runtime::{credential, error, receipt};
#[cfg(any(test, feature = "test-support"))]
pub(crate) use adk_test_support::test_support;

#[cfg(any(test, feature = "test-support"))]
pub use adk_runtime::config::test_env::panic_probe as test_env_panic_probe;

#[macro_use]
mod enum_label_macros;

#[path = "server/routes/agents_turn_target.rs"]
pub mod agents_turn_target;

pub mod services {
    pub mod automation;
    pub(crate) use adk_engine::services::api_friction;
    #[cfg(any(test, feature = "test-support"))]
    pub use adk_engine::services::discord_config_audit;
    pub(crate) use adk_engine::services::dispatched_sessions;
    pub use adk_engine::services::hang_forensics;
    pub(crate) use adk_engine::services::imsg_reply;
    pub(crate) use adk_engine::services::queue;
    pub(crate) use adk_engine::services::runtime_ports;
    #[cfg(any(test, feature = "test-support"))]
    pub use adk_engine::services::session_activity;
    #[cfg(test)]
    pub(crate) use adk_engine::services::turn_cancel_queue_guard;
    #[cfg(any(test, feature = "test-support"))]
    pub use adk_engine::services::turn_lifecycle;
    pub(crate) use adk_engine::services::turn_orchestrator;
    pub(crate) use adk_engine::services::{
        agents, maintenance, session_resume, turn_cancel_finalizer,
    };
    pub(crate) use adk_engine::services::{decision_gate, project_engine, routines};
    pub(crate) use adk_runtime::services::agent_identity;
    pub(crate) use adk_runtime::services::agent_protocol;
    pub(crate) use adk_runtime::services::agy_acp;
    pub(crate) use adk_runtime::services::channel_roles;
    pub(crate) use adk_runtime::services::claude;
    #[cfg(any(test, feature = "test-support"))]
    pub use adk_runtime::services::claude_command;
    #[cfg(all(test, unix))]
    pub(crate) use adk_runtime::services::dcserver_singleton;
    pub(crate) use adk_runtime::services::mcp_config;
    pub(crate) use adk_runtime::services::resident_loops;
    #[cfg(test)]
    pub(crate) use adk_runtime::services::runtime_store;
    pub(crate) use adk_runtime::services::session_forwarding;

    pub(crate) use adk_runtime::services::claude_tui;
    pub(crate) use adk_runtime::services::cluster;
    pub(crate) use adk_runtime::services::codex;
    pub(crate) use adk_runtime::services::codex_tui;
    pub(crate) use adk_runtime::services::git;
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) use adk_runtime::services::hosted_admission;
    pub(crate) use adk_runtime::services::hosted_launch;
    pub(crate) use adk_runtime::services::memory;
    pub(crate) use adk_runtime::services::message_outbox;

    pub(crate) use adk_runtime::services::observability;
    pub(crate) use adk_runtime::services::platform;
    pub(crate) use adk_runtime::services::process;
    #[cfg(test)]
    pub(crate) use adk_runtime::services::process_boot;
    pub(crate) use adk_runtime::services::provider;
    pub(crate) mod provider_stream;
    #[cfg(any(test, feature = "test-support"))]
    pub use adk_runtime::services::provider_auth_profile;
    pub use adk_runtime::services::provider_cli;
    pub(crate) use adk_runtime::services::provider_hosting;
    pub(crate) use adk_runtime::services::session_backend;
    pub(crate) use adk_runtime::services::session_host;
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) use adk_runtime::services::session_identity_metadata;
    pub(crate) use adk_runtime::services::settings;
    pub(crate) use adk_runtime::services::termination_audit;
    pub(crate) use adk_runtime::services::tmux_common;

    pub(crate) use adk_runtime::services::tui_input;
    pub(crate) use adk_runtime::services::tui_o;
    pub use adk_runtime::services::tui_prompt_control;
    pub(crate) use adk_runtime::services::tui_prompt_dedupe;
    pub(crate) use adk_runtime::services::tui_turn_state;
    pub(crate) use adk_runtime::services::turn_host;
    pub(crate) use adk_runtime::services::turn_summary_line;

    pub mod discord {

        pub mod agent_handoff;
        mod catch_up;
        pub mod chat_cards;
        pub mod decision_forums;
        pub mod delegation_card;
        pub mod e2e_control;
        #[cfg(any(test, feature = "test-support"))]
        pub mod host_teardown_fixture_test_host;
        mod model_picker_interaction;
        #[cfg(test)]
        mod org_writer;
        mod picker_components;
        mod reaction_cleanup;
        mod safety_refusal;
        #[cfg(unix)]
        mod session_choice;
        #[cfg(all(test, unix))]
        mod session_locator_fixture_test_support;
        pub mod session_notice_delivery;
        mod sidecar_interaction;
        #[cfg(unix)]
        pub mod subagent_card;
        pub mod user_pairing;
        #[cfg(test)]
        mod stall_recovery {
            mod ke_queue_tests;
            #[cfg(unix)]
            mod ke_queue_unix_tests;
        }
        #[cfg(test)]
        mod dl_misc_test_host;
        #[cfg(all(test, unix))]
        mod dl_misc_unix_test_host;
        #[cfg(test)]
        mod dl_recovery_engine_test_host;
        #[cfg(all(test, unix))]
        mod dl_session_termination_test_host;
        #[cfg(all(test, unix))]
        mod dl_session_termination_unix_test_host;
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
        use crate::services::turn_orchestrator::QueuePersistenceContext;
        pub use crate::services::turn_orchestrator::{
            FinishTurnResult, HeadlessTurnStartError, InterventionMode,
        };
        pub use adk_engine::services::discord::internal_api;
        pub use adk_runtime::services::session_transition;
        #[cfg(test)]
        use adk_session::build_adk_session_key;
        use bot_runtime::{
            DEFERRED_RESTART_POLL_INTERVAL, RESTART_REPORT_FLUSH_INTERVAL, UPLOAD_CLEANUP_INTERVAL,
            UPLOAD_MAX_AGE, mark_reconcile_complete,
        };
        use catch_up::catch_up_missed_messages;
        #[cfg(unix)]
        pub use commands::stop::run_hosted_agent_stop;
        use formatting::Context;
        use formatting::text_reply;
        use formatting::truncate_str;
        #[cfg(any(test, feature = "test-support"))]
        pub use mailbox_finish::mailbox_finish_cancelled_turn;
        use mailbox_finish::{
            MailboxLookup, mailbox_finish_cancelled_turn_on, unavailable_finish_turn_result,
        };
        use mailbox_ops::mailbox_restart_drain_all;
        #[cfg(any(test, feature = "test-support"))]
        pub use mailbox_ops::mailbox_try_start_turn_kinded;
        use mailbox_probe::{
            channel_runs_turn, settled_turn_channels, settled_turn_channels_by,
            settlement_holds_turn_or_unreadable,
        };
        use mailbox_stop::mailbox_cancel_active_turn;
        use outbound::bot_http::RuntimeHttpCache;
        use queue_dispatch::kickoff::kickoff_idle_queues;
        pub use queue_io::input_owner::ingress::takes_start as owner_takes_start;
        #[cfg(all(any(test, feature = "test-support"), unix))]
        pub use queue_io::input_owner::ingress::{
            execution as owner_execution_for_test, installed as input_owner_installed_for_test,
        };
        #[cfg(all(any(test, feature = "test-support"), unix))]
        pub use queue_io::input_owner::origin::Execution as OwnerExecutionForTest;
        use queue_io::spawn_turn_completion_idle_queue_listener;
        #[cfg(unix)]
        pub use recovery_engine::session_reader::local_reconnect_health as session_reconnect_health;
        use recovery_known_ids::recovery_known_arms_and_ids;
        #[cfg(all(test, unix))]
        use router::TurnKind;
        #[cfg(all(any(test, feature = "test-support"), unix))]
        pub use runtime_bootstrap::routine_gateway_for_test;
        #[cfg(test)]
        use session_runtime::create_git_worktree;
        #[cfg(any(test, feature = "test-support"))]
        use session_runtime::rebind_channel_session;
        #[cfg(any(test, feature = "test-support"))]
        pub use session_runtime::resume_launch_state_for_tests;
        use session_runtime::{
            RuntimeChannelBindingStatus, auto_restore_session_force, provider_handles_channel,
            resolve_runtime_channel_binding_status,
        };
        pub use settings::direct_role_binding as direct_channel_role_binding;
        use settings::{
            check_auth, check_owner, cleanup_old_uploads, direct_role_binding, load_bot_settings,
        };
        pub use skills_scan::scan_skills;
        use synthetic_headless_message_id::is_synthetic_headless_message_id_raw;
        #[cfg(all(any(test, feature = "test-support"), unix))]
        pub use test_fixtures::{
            RestGuardForTest, gateway_context_for_test, input_mailbox_for_test,
            input_queue_path_for_test, ready_gateway_for_test, rest_for_test,
        };
        use tokio::sync::Mutex;
        use turn_admission::{is_allowed_turn_sender, strip_monitor_auto_turn_origin};

        use adk_engine::services::discord::recovery_known_ids;
        use adk_engine::services::discord::synthetic_headless_message_id;
        use adk_engine::services::discord::tmux_error_detect;
        pub mod session_identity;
        pub use adk_runtime::services::org_schema;
        pub use adk_runtime::services::response_sanitizer;
        pub use adk_runtime::services::runtime_store;
        pub use adk_runtime::services::session_notice;
        use adk_runtime::services::tui_task_card;
        #[cfg(any(test, feature = "test-support"))]
        pub use router::test_fixture::{
            make_shared_data_for_tests, make_shared_data_for_tests_with_barrier,
            make_shared_data_for_tests_with_storage,
        };

        pub mod a2ui;
        pub mod adk_session;
        pub mod admin_host_guard;
        pub mod agentdesk_config;
        pub mod agy_delivery;
        pub mod bot_runtime;
        pub mod bot_settings_state;
        pub mod command_audit;
        pub mod commands;
        pub mod decisions;
        pub mod discord_io;
        pub mod e2e_channels;
        #[cfg(unix)]
        pub mod external_adopt;
        #[cfg(test)]
        #[path = "mod_tests/followup_retry_requeue_tests.rs"]
        pub mod followup_retry_requeue_tests;
        pub mod formatting;
        pub mod gateway;
        pub mod gateway_holder;
        pub mod gateway_tenure;
        #[cfg(test)]
        #[path = "mod_tests/global_active_counter_tests.rs"]
        pub mod global_active_counter_tests;
        pub mod global_stop;
        pub mod grant_fence;
        pub mod health;
        pub mod host_defer_gate;
        pub mod host_key_derivation;
        pub mod host_liveness;
        pub mod host_teardown_gate;
        #[cfg(unix)]
        #[cfg(test)]
        #[path = "execution_identity/hosted_observation_tests.rs"]
        mod hosted_observation_tests;
        pub mod http;
        pub mod id_bridge;
        #[cfg(test)]
        #[path = "mod_tests/idle_cleanup_selector_tests.rs"]
        pub mod idle_cleanup_selector_tests;
        #[cfg(all(test, unix))]
        #[path = "mod_tests/idle_queue_background_supersede_tests.rs"]
        pub mod idle_queue_background_supersede_tests;
        #[cfg(test)]
        pub mod krx_claude_tests;
        #[cfg(test)]
        pub mod krx_config_tests;
        pub mod krx_session_host_test_host;
        pub mod krx_tui_o_test_host;
        #[cfg(test)]
        #[path = "mod_tests/last_message_checkpoint_tests.rs"]
        pub mod last_message_checkpoint_tests;
        pub mod mailbox_finish;
        pub mod mailbox_ops;
        pub mod mailbox_probe;
        pub mod mailbox_stop;
        pub mod metrics;
        pub mod model_catalog;
        #[cfg(unix)]
        pub mod native_owners;
        pub mod official_range;
        pub mod outbound;
        pub mod pg_wakeup;
        pub mod placeholder_sweeper;
        pub mod previous_provider_session;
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
        pub mod reaction_lifecycle;
        pub mod restart_report;
        pub mod restart_terminal_proof;
        pub mod router;
        pub mod runtime_bootstrap;
        #[cfg(any(unix, test, feature = "test-support"))]
        pub mod session_owner_port;
        #[cfg(unix)]
        pub mod session_termination;
        pub mod shared_memory;
        pub mod startup_doctor;
        pub mod tui_prompt_relay;

        pub mod receipt_settle;
        pub mod recovery_engine;
        pub mod relay_health;
        #[path = "health/routine_delivery.rs"]
        pub mod routine_delivery;
        pub mod restore_context {
            pub const RESTORE_END: &str = "[이전 대화 복원 끝 — 여기까지는 참고용이며, 아래가 지금 처리할 사용자 요청입니다.]";
        }
        pub mod safety_refusal_card;
        pub mod semantic_boundaries;
        pub mod session_canonical_identity;
        pub mod session_idle_cleanup;
        pub mod session_locator;
        pub mod session_runtime;
        pub mod session_status_hook;
        pub mod settings;
        pub mod shared_data;
        pub mod shared_state;
        pub mod skills_scan;
        pub mod status_panel_orphan_store;
        pub mod subagent_events;
        pub mod task_notification_delivery;
        pub mod task_supervisor;
        #[cfg(any(test, feature = "test-support"))]
        pub mod test_fixtures;
        pub mod thread_api;
        pub mod turn_admission;
        pub mod turn_completion_events;
        pub mod turn_end_wip_warning;
        #[allow(clippy::too_many_arguments)]
        pub mod turn_finalizer;
        pub mod turn_presence;
        pub mod turn_retirement;
        pub mod turn_stop;
        pub mod turn_view_reconciler;
        pub mod zombie_foreground_release;

        use crate::services::agent_protocol::DEFAULT_ALLOWED_TOOLS;
        use crate::services::discord::health::state::EngineRuntime;
        pub use crate::services::discord::health::state::session::CoreState;
        use crate::services::provider::{CancelToken, ProviderKind};
        use crate::services::turn_orchestrator::ChannelMailboxHandle;
        pub use crate::services::turn_orchestrator::ChannelMailboxRegistry;
        use crate::services::turn_orchestrator::HasPendingSoftQueueResult;
        pub use crate::services::turn_orchestrator::Intervention;
        use crate::services::turn_orchestrator::{
            ActiveTurnKind, CancelActiveTurnResult, CancelQueuedMessageResult,
            ChannelMailboxSnapshot, QueueExitEvent, QueueExitKind,
        };
        pub use crate::ui::ai_screen::{HistoryItem, HistoryType};
        pub use bot_runtime::Data;
        pub use bot_runtime::advance_last_message_checkpoint;
        #[cfg(any(test, feature = "test-support"))]
        pub use bot_runtime::check_deferred_restart;
        #[cfg(any(test, feature = "test-support"))]
        pub use bot_runtime::increment_counter;
        pub use bot_runtime::{Error, increment_global_active};
        use mailbox_probe::mailbox_has_blocking_active_turn_or_unreachable;
        use session_runtime::{
            auto_restore_session, bootstrap_thread_session, resolve_is_dm_channel,
            resolve_thread_parent, synthetic_thread_channel_name,
        };
        use synthetic_headless_message_id::is_internal_message_id;

        #[cfg(all(any(test, feature = "test-support"), target_os = "linux"))]
        pub use bot_runtime::mark_reconcile_complete_for_test;
        pub(in crate::services::discord) use bot_runtime::saturating_decrement_counter;
        pub(in crate::services::discord) use bot_runtime::saturating_decrement_global_active;
        use bot_settings_state::CHANNEL_ROSTER_MAX_USERS;
        pub use bot_settings_state::DiscordBotSettings;
        pub use bot_settings_state::ModelPickerPendingState;
        pub(super) use bot_settings_state::UserRecord;
        use discord_io::rate_limit_wait;
        pub use discord_io::{send_file_to_channel, send_message_to_channel};
        pub(in crate::services::discord) use mailbox_finish::mailbox_clear_recovery_marker;
        pub use mailbox_finish::{mailbox_clear_channel, mailbox_finish_judged_turn};
        #[cfg(any(test, feature = "test-support"))]
        pub use mailbox_finish::{mailbox_finish_turn, mailbox_finish_turn_if_matches};
        pub use mailbox_ops::mailbox_enqueue_intervention;
        use mailbox_ops::mailbox_snapshot;
        pub use mailbox_ops::mailbox_try_start_turn;
        #[cfg(any(unix, test, feature = "test-support"))]
        pub use session_owner_port::SESSION_OWNER_PORT;

        use crate::domain::ids::{ChannelId, MessageId, UserId};
        use poise::serenity_prelude as serenity;
        pub use prompt_builder::DispatchProfile;
        pub(in crate::services::discord) use queue_dispatch::MailboxEnqueueOutcome;
        use queue_dispatch::persistence_context as queue_persistence_context;
        use queue_exit::apply_queue_exit_feedback;
        #[cfg(any(test, feature = "test-support"))]
        pub use queue_exit::queue_exit_feedback_emoji;
        pub use queue_io::decision_drain;
        #[cfg(all(any(test, feature = "test-support"), unix))]
        pub use queue_io::input_owner::claude_handoff::observe_busy as observe_owned_claude_busy_for_test;
        pub(in crate::services::discord) use queue_io::{
            schedule_deferred_idle_queue_kickoff, schedule_deferred_idle_queue_kickoff_immediate,
        };
        pub(crate) use receipt_settle::settle_v2_drops;
        #[cfg(any(test, feature = "test-support"))]
        pub use session_notice::input_notice::input_notice_content;
        use session_runtime::DiscordSession;

        use settings::{
            RoleBinding, load_last_session_path_async,
            validate_bot_channel_routing_with_provider_channel,
        };
        pub use settings::{
            load_discord_bot_launch_configs, resolve_discord_bot_provider,
            resolve_discord_token_by_hash,
        };
        pub use shared_data::SharedData;
        pub(in crate::services) use shared_state::DispatchRoutingState;
        pub(in crate::services) use shared_state::RestartLifecycle;
        pub(in crate::services) use shared_state::SessionOverrideState;
        use std::collections::HashMap;
        #[cfg(any(test, feature = "test-support"))]
        use std::fs;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};
        #[cfg(any(test, feature = "test-support"))]
        pub use synthetic_headless_message_id::INTERNAL_MESSAGE_ID_START;
        #[cfg(any(test, feature = "test-support"))]
        pub use synthetic_headless_message_id::SYNTHETIC_HEADLESS_MESSAGE_ID_FLOOR;
    }
}

#[cfg(test)]
#[path = "config/runtime_root_guard/test_process.rs"]
mod test_process;
