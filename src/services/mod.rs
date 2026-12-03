pub(crate) use adk_engine::services::agent_channels;
pub use adk_engine::services::agents;
pub use adk_engine::services::api_friction;
pub use adk_engine::services::auto_queue;
pub use adk_engine::services::automation_candidate_materializer;
pub use adk_engine::services::campaign_execution;
pub use adk_engine::services::codex_tmux_wrapper;
pub use adk_engine::services::decision_gate;
pub use adk_runtime::services::agent_protocol;
pub use adk_runtime::services::agent_recovery;
pub(crate) use adk_runtime::services::agy_acp;
pub use adk_runtime::services::analytics;
pub(crate) use adk_runtime::services::channel_roles;
pub use adk_runtime::services::claude;
pub(crate) use adk_runtime::services::claude_command;
#[cfg(test)]
pub use adk_runtime::services::claude_compact_trigger;
pub use adk_runtime::services::claude_tui;
pub use adk_runtime::services::cluster;
pub use adk_runtime::services::codex;
pub use adk_runtime::services::codex_tui;
// Storage primitives remain dormant until the input actor is wired.
pub use adk_runtime::services::cswap;
pub(crate) use adk_runtime::services::dcserver_singleton;
pub mod discord;
pub(crate) use adk_engine::services::calendar_sync;
pub use adk_engine::services::discord_config_audit;
pub use adk_engine::services::discord_dm_reply_store;
pub use adk_engine::services::dispatch_watchdog;
pub use adk_engine::services::dispatched_sessions;
pub use adk_engine::services::dispatches;
pub use adk_engine::services::dispatches_followup;
pub(crate) use adk_engine::services::engine_runtime;
pub use adk_engine::services::explicit_auth_route;
pub use adk_engine::services::github_issue_creation;
pub(crate) use adk_engine::services::hang_forensics;
pub use adk_engine::services::health_diagnostics;
pub(crate) use adk_engine::services::imsg_reply;
#[cfg(test)]
pub use adk_engine::services::issue_announcements;
pub use adk_engine::services::kakao;
pub use adk_engine::services::kanban;
pub use adk_engine::services::kanban_cards;
pub use adk_engine::services::maintenance;
pub(crate) use adk_engine::services::message_outbox_circuit_authority;
pub use adk_engine::services::message_outbox_recovery;
pub use adk_runtime::services::disk_monitor;
pub use adk_runtime::services::dispatch_gate;
pub use adk_runtime::services::git;
pub(crate) use adk_runtime::services::herdr_admission;
pub(crate) use adk_runtime::services::herdr_launch;
pub use adk_runtime::services::mcp_config;
pub use adk_runtime::services::memory;
pub use adk_runtime::services::message_outbox;
pub use adk_runtime::services::monitoring_store;
pub(crate) use adk_runtime::services::tui_input;

// Flat path of `dispatches::discord_delivery`, kept for existing import sites.
#[allow(unused_imports)]
pub(crate) use dispatches::discord_delivery;

pub mod observability {
    // Named instead of a glob so the layer audit can follow each path to its owner.
    #[allow(unused_imports)]
    pub use adk_runtime::services::observability::{
        AgentQualityEvent, AnalyticsCounterSnapshot, AnalyticsFilters, InvariantAnalyticsFilters,
        InvariantSeverity, InvariantViolation, LIVE_TURN_PROVEN_BY_PROGRESS_INVARIANT, emit,
        emit_agent_quality_event, emit_bridge_latency_spans, emit_dispatch_result,
        emit_guard_fired, emit_inflight_lifecycle_event, emit_intake_latency_spans,
        emit_intake_placeholder_post_failed, emit_recovery_fired, emit_relay_delete,
        emit_relay_delete_result, emit_relay_delivery, emit_turn_cancelled,
        emit_turn_finished_with_dispatch_kind, emit_turn_started, emit_watcher_replaced, events,
        init_observability, metrics, record_cluster_event, record_idle_cleanup_preserved,
        record_invariant_check, record_invariant_check_with_severity, recovery_audit,
        report_relay_signal_threshold_crossings_pg, retention, session_inventory, turn_lifecycle,
        watcher_latency,
    };
    #[cfg(any(test, feature = "test-support"))]
    #[allow(unused_imports)]
    pub use adk_runtime::services::observability::{
        async_test_runtime_lock, emit_fixtures, idle_cleanup_preserved_count,
        lock_env_then_runtime, reset_for_tests, test_runtime_lock,
    };

    #[cfg(test)]
    #[path = "env_runtime_lock_tests.rs"]
    mod test_support;
}
pub use adk_engine::services::onboarding;
pub use adk_engine::services::operator_connectors;
pub use adk_engine::services::pr_summary;
#[cfg(test)]
pub use adk_engine::services::queue;
pub use adk_engine::services::qwen;
pub use adk_engine::services::qwen_tmux_wrapper;
pub(crate) use adk_runtime::services::legacy_body_census;
pub use adk_runtime::services::opencode;
pub(crate) use adk_runtime::services::org_catalog;
pub use adk_runtime::services::pipeline_override;
pub use adk_runtime::services::pipeline_routes;
pub use adk_runtime::services::platform;
pub use adk_runtime::services::process;
pub(crate) use adk_runtime::services::process_boot;
pub use adk_runtime::services::provider;
pub use adk_runtime::services::provider_auth;
pub use adk_runtime::services::provider_auth_profile;
pub use adk_runtime::services::provider_cli;
pub use adk_runtime::services::provider_hosting;
#[cfg(test)]
pub(crate) use adk_runtime::services::provider_output_guard;
pub(crate) use adk_runtime::services::provider_teardown;
// The ROOT restart-report tests share this scheduler probe.
#[cfg(test)]
pub(crate) use adk_engine::services::recovery_defer;
pub use adk_engine::services::review_decision;
pub use adk_engine::services::routines;
pub(crate) use adk_engine::services::running_binary;
pub use adk_engine::services::scheduled_messages;
pub(crate) use adk_engine::services::scheduling;
pub use adk_engine::services::session_activity;
pub use adk_engine::services::session_resume;
pub use adk_engine::services::slo;
pub(crate) use adk_engine::services::stale_turn_reconciler;
#[cfg(test)]
pub(crate) use adk_engine::services::tmux_turn_liveness;
pub use adk_engine::services::tmux_wrapper;
pub(crate) use adk_runtime::services::release_source;
pub use adk_runtime::services::remote_stub;
pub(crate) use adk_runtime::services::resident_loops;
pub use adk_runtime::services::session_backend;
pub use adk_runtime::services::session_forwarding;
pub use adk_runtime::services::session_host;
pub use adk_runtime::services::settings;
pub use adk_runtime::services::stream_json_cli;
pub use adk_runtime::services::termination_audit;
pub use adk_runtime::services::tmux_common;
pub use adk_runtime::services::tmux_diagnostics;
#[cfg(test)]
pub(crate) mod transcript_rotation;
// Output track: the shadow and the dormant writer store, each behind an off-by-default flag.
pub mod tui_o {
    pub mod cutover {
        pub use adk_runtime::services::tui_o::cutover::*;
        #[cfg(all(test, unix))]
        mod child_funnel_tests {
            // The child re-runs whose O funnel tests compile in this crate; the rest are in `child_funnel_tests.rs`.
            use super::test_override::funnel_as_child;

            fn run(prefix: &str, rest: &str) {
                funnel_as_child(&format!("{prefix}{rest}"));
            }

            #[test]
            fn child_w20_idle_range_is_consumed_without_transport() {
                run(
                    "services::discord::session_relay_sink::",
                    "delivery_orchestration_tests::o_delegated_idle_range_is_consumed_once_without_transport_or_evidence",
                );
            }

            #[test]
            fn child_w21_task_response_leaves_no_legacy_claim() {
                run(
                    "services::discord::session_relay_sink::",
                    "task_notification_context::tests::o_delegated_task_response_leaves_no_legacy_claim",
                );
            }

            #[test]
            fn child_w33_stale_leak_recovery_resends_nothing() {
                run(
                    "services::discord::health::recovery::",
                    "o_stale_leak_cut_tests::o_delegated_stale_leak_recovery_resends_nothing",
                );
            }
        }
    }
    pub use adk_runtime::services::tui_o::{
        alarm, channel_policy, exact_episode, exact_pg, exact_submission, ownership, repost,
        shadow, store, topology, turn_mode, writer,
    };
}
pub use adk_engine::services::turn_cancel_finalizer;
#[cfg(test)]
pub use adk_engine::services::turn_cancel_queue_guard;
pub use adk_engine::services::turn_lifecycle;
pub use adk_engine::services::turn_orchestrator;
pub(crate) use adk_runtime::services::tui_prompt_control;
pub(crate) use adk_runtime::services::tui_prompt_dedupe;
pub(crate) use adk_runtime::services::tui_turn_state;
pub(crate) use adk_runtime::services::turn_host;
pub(crate) use adk_runtime::services::turn_summary_line;

#[cfg(test)]
pub(crate) mod krx_claude_tests;
#[cfg(test)]
mod krx_config_tests;
#[cfg(test)]
mod krx_db_b_tests;
#[cfg(test)]
pub(crate) mod krx_db_tests;
#[cfg(all(test, unix))]
mod krx_db_unix_tests;
#[cfg(test)]
mod provider_output_guard_tests;

pub(crate) use adk_runtime::services::session_identity_metadata;
