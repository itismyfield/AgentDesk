//! Engine crate built from the files in place; the parent re-exports each module under its old path.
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

// Lower modules under the paths the engine sources name them by.
pub(crate) use adk_runtime::auto_queue_log;
pub(crate) use adk_runtime::config;
pub(crate) use adk_runtime::config_live_reload;
pub(crate) use adk_runtime::credential;
pub(crate) use adk_runtime::db;
pub(crate) use adk_runtime::domain;
pub(crate) use adk_runtime::error;
pub(crate) use adk_runtime::eventbus;
pub(crate) use adk_runtime::logging;
pub(crate) use adk_runtime::phase_gate;
pub(crate) use adk_runtime::pipeline;
pub(crate) use adk_runtime::runtime_layout;
pub(crate) use adk_runtime::utils;

pub mod api_caller_observability;
pub mod app_state;
pub mod compat;
pub mod dispatch;
pub mod engine;
pub mod github;
pub mod kanban;
pub mod manual_intervention;
pub mod reconcile;
pub mod supervisor;
pub mod ui;

// The scoped `dead_code` allows below moved here from the parent's `mod` lines unchanged.
pub mod services {
    pub(crate) use adk_runtime::services::agent_protocol;
    pub(crate) use adk_runtime::services::agent_recovery;
    pub(crate) use adk_runtime::services::channel_roles;
    pub(crate) use adk_runtime::services::claude;
    pub(crate) use adk_runtime::services::claude_command;
    pub(crate) use adk_runtime::services::claude_tui;
    pub(crate) use adk_runtime::services::cluster;
    pub(crate) use adk_runtime::services::codex;
    pub(crate) use adk_runtime::services::codex_tui;
    pub(crate) use adk_runtime::services::dispatch_gate;
    pub(crate) use adk_runtime::services::git;
    pub(crate) use adk_runtime::services::legacy_body_census;
    pub(crate) use adk_runtime::services::memory;
    pub(crate) use adk_runtime::services::message_outbox;
    pub(crate) use adk_runtime::services::observability;
    pub(crate) use adk_runtime::services::opencode;
    pub(crate) use adk_runtime::services::pane_readiness;
    pub(crate) use adk_runtime::services::pipeline_override;
    pub(crate) use adk_runtime::services::pipeline_routes;
    pub(crate) use adk_runtime::services::platform;
    pub(crate) use adk_runtime::services::process;
    pub(crate) use adk_runtime::services::process_boot;
    pub(crate) use adk_runtime::services::provider;
    pub(crate) use adk_runtime::services::provider_auth_profile;
    pub(crate) use adk_runtime::services::provider_cli;
    pub(crate) use adk_runtime::services::resident_loops;
    pub(crate) use adk_runtime::services::session_backend;
    pub(crate) use adk_runtime::services::session_forwarding;
    pub(crate) use adk_runtime::services::session_host;
    pub(crate) use adk_runtime::services::session_identity_metadata;
    pub(crate) use adk_runtime::services::settings;
    pub(crate) use adk_runtime::services::stream_json_cli;
    pub(crate) use adk_runtime::services::task_completion_v1;
    pub(crate) use adk_runtime::services::termination_audit;
    pub(crate) use adk_runtime::services::tmux_common;
    pub(crate) use adk_runtime::services::tmux_diagnostics;
    pub(crate) use adk_runtime::services::tui_input;
    pub(crate) use adk_runtime::services::tui_o;
    pub(crate) use adk_runtime::services::tui_prompt_control;
    pub(crate) use adk_runtime::services::tui_prompt_dedupe;
    pub(crate) use adk_runtime::services::tui_turn_state;

    pub mod agent_channels;
    pub mod agents;
    pub mod api_friction;
    pub mod auto_queue;
    pub mod automation_candidate_contract;
    pub mod automation_candidate_materializer;
    pub mod calendar_sync;
    pub mod campaign_execution;
    pub mod codex_tmux_wrapper;
    pub mod decision_gate;
    pub mod discord_config_audit;
    pub mod discord_dm_reply_store;
    pub mod dispatch_watchdog;
    pub mod dispatched_sessions;
    pub mod dispatches;
    pub mod dispatches_followup;
    pub mod engine_runtime;
    pub mod escalation_cooldown;
    pub mod explicit_auth_route;
    pub mod github_issue_creation;
    pub mod hang_forensics;
    pub mod health_diagnostics;
    pub mod imsg_reply;
    pub mod issue_announcements;
    pub mod kakao;
    pub mod kakao_message;
    pub mod kanban;
    pub mod kanban_cards;
    pub mod maintenance;
    pub mod manual_steer;
    pub mod message_outbox_circuit_authority;
    #[cfg(test)]
    mod message_outbox_circuit_authority_tests;
    pub mod message_outbox_recovery;
    pub mod message_outbox_recovery_support;
    #[cfg(test)]
    mod message_outbox_recovery_tests;
    pub mod onboarding;
    #[allow(dead_code)]
    pub mod operator_connectors;
    #[allow(dead_code)]
    pub mod pr_summary;
    pub mod provider_error_transcript;
    pub mod provider_exec;
    pub mod provider_runtime;
    pub mod queue;
    pub mod qwen;
    pub mod qwen_tmux_wrapper;
    // Root restart-report tests read its invocation counter.
    #[cfg(any(test, feature = "test-support"))]
    pub mod recovery_defer;
    pub mod retrospectives;
    pub mod review_decision;
    pub mod routines;
    pub mod running_binary;
    pub mod scheduled_messages;
    pub mod scheduling;
    pub mod session_activity;
    pub mod session_resume;
    pub mod session_selector_validity;
    pub mod slo;
    pub mod stale_turn_reconciler;
    pub mod tmux_turn_liveness;
    pub mod tmux_wrapper;
    pub mod tool_output_guard;
    pub mod turn_cancel_finalizer;
    pub mod turn_cancel_queue_guard;
    pub mod turn_lifecycle;
    pub mod turn_orchestrator;

    pub mod discord {
        pub(crate) use adk_runtime::services::discord::org_schema;
        pub(crate) use adk_runtime::services::discord::runtime_store;
        pub(crate) use adk_runtime::services::discord::session_transition;

        pub mod busy_followup_retry_store;
        pub mod checkpoint_retention;
        pub mod inject_disposition;
        pub mod internal_api;
        pub mod recovery_known_ids;
        pub mod synthetic_headless_message_id;
        pub mod tmux_error_detect;
    }
}

// Marks this binary's test process before libtest starts threads, as the parent does for its own.
#[cfg(test)]
#[path = "config/runtime_root_guard/test_process.rs"]
mod test_process;
