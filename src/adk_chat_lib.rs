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
    pub(crate) use adk_runtime::services::mcp_config;
    pub(crate) use adk_runtime::services::resident_loops;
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

    pub mod chat {

        #[path = "../discord/button_cards.rs"]
        pub mod button_cards;
        #[path = "../discord/catch_up.rs"]
        mod catch_up;
        #[path = "../discord/decision_forums.rs"]
        pub mod decision_forums;
        #[path = "../discord/delegation_card.rs"]
        pub mod delegation_card;
        #[path = "e2e/control.rs"]
        pub mod e2e_control;
        pub mod handoff;
        #[cfg(any(test, feature = "test-support"))]
        #[path = "host/teardown_fixture_test_host.rs"]
        pub mod host_teardown_fixture_test_host;
        #[path = "../discord/model_picker_interaction.rs"]
        mod model_picker_interaction;
        #[cfg(test)]
        #[path = "settings/org_writer.rs"]
        mod org_writer;
        #[path = "../discord/picker_components.rs"]
        mod picker_components;
        #[path = "../discord/reaction_cleanup.rs"]
        mod reaction_cleanup;
        #[path = "../discord/safety_refusal.rs"]
        mod safety_refusal;
        #[cfg(unix)]
        #[path = "../discord/session_choice.rs"]
        mod session_choice;
        #[cfg(all(test, unix))]
        #[path = "session/locator_fixture_test_support.rs"]
        mod session_locator_fixture_test_support;
        #[path = "../discord/session_notice_delivery.rs"]
        pub mod session_notice_delivery;
        #[path = "../discord/sidecar_interaction.rs"]
        mod sidecar_interaction;
        #[cfg(unix)]
        #[path = "../discord/subagent_card.rs"]
        pub mod subagent_card;
        #[path = "../discord/user_pairing.rs"]
        pub mod user_pairing;
        #[cfg(test)]
        #[path = "watch/stall_recovery"]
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
        pub use crate::services::turn_orchestrator::{
            FinishTurnResult, HeadlessTurnStartError, InterventionMode,
        };
        #[cfg(unix)]
        pub use actions::stop::run_hosted_agent_stop;
        pub use adk_engine::services::local_api;
        pub use adk_runtime::services::session_transition;
        use bot_runtime::{
            DEFERRED_RESTART_POLL_INTERVAL, RESTART_REPORT_FLUSH_INTERVAL, UPLOAD_CLEANUP_INTERVAL,
            UPLOAD_MAX_AGE, mark_reconcile_complete,
        };
        #[cfg(all(any(test, feature = "test-support"), unix))]
        pub use connect::routine_gateway_for_test;
        #[cfg(any(test, feature = "test-support"))]
        use formatting::Context;
        use formatting::tool_markdown::truncate_str;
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
        pub use queue::input_owner::ingress::takes_start as owner_takes_start;
        #[cfg(all(any(test, feature = "test-support"), unix))]
        pub use queue::input_owner::ingress::{
            execution as owner_execution_for_test, installed as input_owner_installed_for_test,
        };
        #[cfg(all(any(test, feature = "test-support"), unix))]
        pub use queue::input_owner::origin::Execution as OwnerExecutionForTest;
        use queue::spawn_turn_completion_idle_queue_listener;
        use queue_dispatch::kickoff::kickoff_idle_queues;
        #[cfg(unix)]
        pub use recovery::session_reader::local_reconnect_health as session_reconnect_health;
        use recovery_known_ids::recovery_known_arms_and_ids;
        #[cfg(any(test, feature = "test-support"))]
        use session_runtime::rebind_channel_session;
        #[cfg(any(test, feature = "test-support"))]
        pub use session_runtime::resume_launch_state_for_tests;
        use session_runtime::{
            RuntimeChannelBindingStatus, auto_restore_session_force, provider_handles_channel,
            resolve_runtime_channel_binding_status,
        };
        use settings::{
            check_auth, check_owner, cleanup_old_uploads, direct_role_binding, load_bot_settings,
        };
        use shared_state::RuntimeHttpCache;
        use synthetic_id::is_synthetic_headless_message_id_raw;
        #[cfg(all(any(test, feature = "test-support"), unix))]
        pub use test_fixtures::{
            RestGuardForTest, gateway_context_for_test, input_mailbox_for_test,
            input_queue_path_for_test, ready_gateway_for_test, rest_for_test,
        };
        use tokio::sync::Mutex;
        use turn_admission::{is_allowed_turn_sender, strip_monitor_auto_turn_origin};

        use adk_engine::services::provider_error_text;
        use adk_engine::services::recovery_known_ids;
        use adk_engine::services::turn_ports::synthetic_id;
        #[path = "session/identity.rs"]
        pub mod session_identity;
        pub use adk_runtime::services::org_schema;
        pub use adk_runtime::services::response_sanitizer;
        pub use adk_runtime::services::runtime_store;
        pub use adk_runtime::services::session_notice;
        use adk_runtime::services::tui_task_card;
        #[cfg(any(test, feature = "test-support"))]
        pub use input::test_fixture::{
            make_shared_data_for_tests, make_shared_data_for_tests_with_barrier,
            make_shared_data_for_tests_with_storage,
        };

        #[path = "../discord/a2ui/mod.rs"]
        pub mod a2ui;
        pub mod actions;
        #[path = "session/key.rs"]
        pub mod adk_session;
        #[path = "host/admin_guard.rs"]
        pub mod admin_host_guard;
        #[path = "settings/agentdesk_config.rs"]
        pub mod agentdesk_config;
        #[path = "answer/agy/mod.rs"]
        pub mod agy_delivery;
        #[path = "state/bot_runtime.rs"]
        pub mod bot_runtime;
        #[path = "settings/bot_state.rs"]
        pub mod bot_settings_state;
        #[path = "actions/audit.rs"]
        pub mod command_audit;
        #[path = "../discord/connect.rs"]
        pub mod connect;
        pub mod decisions;
        #[path = "../discord/discord_io.rs"]
        pub mod discord_io;
        #[path = "e2e/channels.rs"]
        pub mod e2e_channels;
        #[cfg(unix)]
        #[path = "session/adopt.rs"]
        pub mod external_sessions;
        #[cfg(test)]
        #[path = "tests/followup_retry_requeue_tests.rs"]
        pub mod followup_retry_requeue_tests;
        #[path = "../discord/formatting.rs"]
        pub mod formatting;
        #[path = "../discord/gateway.rs"]
        pub mod gateway;
        #[path = "lease/holder.rs"]
        pub mod gateway_holder;
        #[path = "lease/tenure.rs"]
        pub mod gateway_tenure;
        #[cfg(test)]
        #[path = "tests/global_active_counter_tests.rs"]
        pub mod global_active_counter_tests;
        #[path = "stop/everything.rs"]
        pub mod global_stop;
        #[path = "stop/grant_fence.rs"]
        pub mod grant_fence;
        #[path = "host/defer_gate.rs"]
        pub mod host_defer_gate;
        #[path = "session/host_key.rs"]
        pub mod host_key_derivation;
        #[path = "host/liveness.rs"]
        pub mod host_liveness;
        #[path = "host/teardown_gate.rs"]
        pub mod host_teardown_gate;
        #[cfg(unix)]
        #[cfg(test)]
        #[path = "session/execution_identity/hosted_observation_tests.rs"]
        mod hosted_observation_tests;
        #[path = "../discord/http.rs"]
        pub mod http;
        #[cfg(test)]
        #[path = "tests/idle_cleanup_selector_tests.rs"]
        pub mod idle_cleanup_selector_tests;
        #[cfg(all(test, unix))]
        #[path = "tests/idle_queue_background_supersede_tests.rs"]
        pub mod idle_queue_background_supersede_tests;
        #[path = "../discord/ids.rs"]
        pub mod ids;
        pub mod input;
        #[cfg(test)]
        pub mod krx_claude_tests;
        #[cfg(test)]
        pub mod krx_config_tests;
        pub mod krx_session_host_test_host;
        pub mod krx_tui_o_test_host;
        #[cfg(test)]
        #[path = "tests/last_message_checkpoint_tests.rs"]
        pub mod last_message_checkpoint_tests;
        #[path = "queue/mailbox_finish.rs"]
        pub mod mailbox_finish;
        #[path = "queue/mailbox_ops.rs"]
        pub mod mailbox_ops;
        #[path = "queue/mailbox_probe.rs"]
        pub mod mailbox_probe;
        #[path = "stop/mailbox.rs"]
        pub mod mailbox_stop;
        #[path = "status/metrics.rs"]
        pub mod metrics;
        pub mod models;
        #[cfg(unix)]
        #[path = "host/owners.rs"]
        pub mod native_owners;
        #[path = "session/official_range.rs"]
        pub mod official_range;
        #[path = "../discord/outbound/mod.rs"]
        pub mod outbound;
        #[path = "state/pg_wakeup.rs"]
        pub mod pg_wakeup;
        #[path = "recovery/gone_status.rs"]
        pub mod placeholder_sweeper;
        #[path = "session/previous.rs"]
        pub mod previous_provider_session;
        pub mod prompt;
        pub mod queue;
        #[path = "queue/dispatch.rs"]
        pub mod queue_dispatch;
        #[path = "queue/exit.rs"]
        pub mod queue_exit;
        #[cfg(test)]
        #[path = "tests/queue_exit_feedback_reconciler_tests.rs"]
        pub mod queue_exit_feedback_reconciler_tests;
        #[path = "queue/marker.rs"]
        pub mod queue_marker;
        #[path = "queue/overflow.rs"]
        pub mod queue_overflow_dlq;
        #[path = "queue/reactions.rs"]
        pub mod queue_reactions;
        #[path = "../discord/reaction_lifecycle.rs"]
        pub mod reaction_lifecycle;
        #[path = "recovery/restart_report.rs"]
        pub mod restart_report;
        #[path = "recovery/restart_proof.rs"]
        pub mod restart_terminal_proof;
        #[cfg(any(unix, test, feature = "test-support"))]
        #[path = "session/owner_port.rs"]
        pub mod session_owner_port;
        #[cfg(unix)]
        #[path = "session/terminate.rs"]
        pub mod session_termination;
        #[path = "prompt/shared_memory.rs"]
        pub mod shared_memory;
        #[path = "recovery/startup_doctor.rs"]
        pub mod startup_doctor;
        pub mod status;
        pub mod terminal;

        #[path = "finish/receipt.rs"]
        pub mod receipt_settle;
        pub mod recovery;
        #[path = "status/relay.rs"]
        pub mod relay_health;
        #[path = "../discord/routine_delivery.rs"]
        pub mod routine_delivery;
        pub mod restore_context {
            pub const RESTORE_END: &str = "[이전 대화 복원 끝 — 여기까지는 참고용이며, 아래가 지금 처리할 사용자 요청입니다.]";
        }
        pub mod cards;
        #[allow(clippy::too_many_arguments)]
        pub mod finish;
        pub mod marks;
        #[path = "../discord/safety_refusal_card.rs"]
        pub mod safety_refusal_card;
        #[path = "session/semantic_boundaries.rs"]
        pub mod semantic_boundaries;
        #[path = "session/canonical.rs"]
        pub mod session_canonical_identity;
        #[path = "session/idle_cleanup.rs"]
        pub mod session_idle_cleanup;
        #[path = "session/locator.rs"]
        pub mod session_locator;
        #[path = "session/runtime.rs"]
        pub mod session_runtime;
        #[path = "session/status_report.rs"]
        pub mod session_status_hook;
        pub mod settings;
        #[path = "state/parts.rs"]
        pub mod shared_state;
        #[path = "prompt/skills.rs"]
        pub mod skills_scan;
        pub mod state;
        #[path = "../discord/status_panel_orphan_store.rs"]
        pub mod status_panel_orphan_store;
        pub mod stop;
        #[path = "cards/subagent_events.rs"]
        pub mod subagent_events;
        #[path = "session/task_supervisor.rs"]
        pub mod task_supervisor;
        #[cfg(any(test, feature = "test-support"))]
        pub mod test_fixtures;
        #[path = "../discord/thread_api.rs"]
        pub mod thread_api;
        #[path = "input/admission.rs"]
        pub mod turn_admission;
        #[path = "finish/events.rs"]
        pub mod turn_completion_events;
        #[path = "finish/wip_warning.rs"]
        pub mod turn_end_wip_warning;
        #[path = "finish/retirement.rs"]
        pub mod turn_retirement;
        pub mod watch;
        #[path = "finish/stale_foreground.rs"]
        pub mod zombie_foreground_release;

        use crate::services::agent_protocol::DEFAULT_ALLOWED_TOOLS;
        use crate::services::chat::status::state::EngineRuntime;
        pub use crate::services::chat::status::state::session::CoreState;
        use crate::services::turn_orchestrator::ChannelMailboxHandle;
        pub use crate::services::turn_orchestrator::ChannelMailboxRegistry;
        use crate::services::turn_orchestrator::HasPendingSoftQueueResult;
        pub use crate::services::turn_orchestrator::Intervention;
        use crate::services::turn_orchestrator::{
            ActiveTurnKind, CancelActiveTurnResult, CancelQueuedMessageResult,
            ChannelMailboxSnapshot, QueueExitEvent, QueueExitKind,
        };
        pub use crate::ui::ai_screen::{HistoryItem, HistoryType};
        use crate::{domain::provider::ProviderKind, services::provider::CancelToken};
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
        use synthetic_id::is_internal_message_id;

        #[cfg(all(any(test, feature = "test-support"), target_os = "linux"))]
        pub use bot_runtime::mark_reconcile_complete_for_test;
        pub(in crate::services::chat) use bot_runtime::saturating_decrement_counter;
        pub(in crate::services::chat) use bot_runtime::saturating_decrement_global_active;
        use bot_settings_state::CHANNEL_ROSTER_MAX_USERS;
        pub use bot_settings_state::DiscordBotSettings;
        pub use bot_settings_state::ModelPickerPendingState;
        pub(super) use bot_settings_state::UserRecord;
        pub(in crate::services::chat) use mailbox_finish::mailbox_clear_recovery_marker;
        pub use mailbox_finish::{mailbox_clear_channel, mailbox_finish_judged_turn};
        #[cfg(any(test, feature = "test-support"))]
        pub use mailbox_finish::{mailbox_finish_turn, mailbox_finish_turn_if_matches};
        pub use mailbox_ops::mailbox_enqueue_intervention;
        use mailbox_ops::mailbox_snapshot;
        pub use mailbox_ops::mailbox_try_start_turn;
        #[cfg(any(unix, test, feature = "test-support"))]
        pub use session_owner_port::SESSION_OWNER_PORT;

        use crate::domain::ids::{ChannelId, MessageId, UserId};
        #[cfg(any(test, feature = "test-support"))]
        use poise::serenity_prelude as serenity;
        pub use prompt::DispatchProfile;
        pub use queue::decision_drain;
        #[cfg(all(any(test, feature = "test-support"), unix))]
        pub use queue::input_owner::claude_handoff::observe_busy as observe_owned_claude_busy_for_test;
        pub(in crate::services::chat) use queue::{
            schedule_deferred_idle_queue_kickoff, schedule_deferred_idle_queue_kickoff_immediate,
        };
        pub(in crate::services::chat) use queue_dispatch::MailboxEnqueueOutcome;
        use queue_dispatch::persistence_context as queue_persistence_context;
        use queue_exit::apply_queue_exit_feedback;
        #[cfg(any(test, feature = "test-support"))]
        pub use queue_exit::queue_exit_feedback_emoji;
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
        pub(in crate::services) use shared_state::DispatchRoutingState;
        pub(in crate::services) use shared_state::RestartLifecycle;
        pub(in crate::services) use shared_state::SessionOverrideState;
        pub use state::SharedData;
        use std::collections::HashMap;
        #[cfg(any(test, feature = "test-support"))]
        use std::fs;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};
        #[cfg(any(test, feature = "test-support"))]
        pub use synthetic_id::INTERNAL_MESSAGE_ID_START;
        #[cfg(any(test, feature = "test-support"))]
        pub use synthetic_id::SYNTHETIC_HEADLESS_MESSAGE_ID_FLOOR;
    }
}

#[cfg(test)]
#[path = "config/runtime_root_guard/test_process.rs"]
mod test_process;
