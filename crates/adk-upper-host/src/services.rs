pub(crate) use agentdesk::upper_host_test_support::{observability, tui_o};
#[path = "discord.rs"]
pub(crate) mod discord;

pub(crate) use adk_engine::services::agent_channels;
pub(crate) use adk_engine::services::agents;
pub(crate) use adk_engine::services::api_friction;
pub(crate) use adk_engine::services::auto_queue;
pub(crate) use adk_engine::services::automation_candidate_materializer;
pub(crate) use adk_engine::services::campaign_execution;
pub(crate) use adk_engine::services::codex_tmux_wrapper;
pub(crate) use adk_engine::services::decision_gate;
pub(crate) use adk_runtime::services::agent_protocol;
pub(crate) use adk_runtime::services::agent_recovery;
pub(crate) use adk_runtime::services::agy_acp;
pub(crate) use adk_runtime::services::analytics;
pub(crate) use adk_runtime::services::channel_roles;
pub(crate) use adk_runtime::services::claude;
pub(crate) use adk_runtime::services::claude_command;
#[cfg(test)]
pub(crate) use adk_runtime::services::claude_compact_trigger;
pub(crate) use adk_runtime::services::claude_tui;
pub(crate) use adk_runtime::services::cluster;
pub(crate) use adk_runtime::services::codex;
pub(crate) use adk_runtime::services::codex_tui;
pub(crate) use adk_runtime::services::cswap;
pub(crate) use adk_runtime::services::dcserver_singleton;
pub(crate) use adk_engine::services::calendar_sync;
pub(crate) use adk_engine::services::discord_config_audit;
pub(crate) use adk_engine::services::discord_dm_reply_store;
pub(crate) use adk_engine::services::dispatch_watchdog;
pub(crate) use adk_engine::services::dispatched_sessions;
pub(crate) use adk_engine::services::dispatches;
pub(crate) use adk_engine::services::dispatches_followup;
pub(crate) use adk_engine::services::engine_runtime;
pub(crate) use adk_engine::services::explicit_auth_route;
pub(crate) use adk_engine::services::github_issue_creation;
pub(crate) use adk_engine::services::hang_forensics;
pub(crate) use adk_engine::services::health_diagnostics;
pub(crate) use adk_engine::services::imsg_reply;
#[cfg(test)]
pub(crate) use adk_engine::services::issue_announcements;
pub(crate) use adk_engine::services::kakao;
pub(crate) use adk_engine::services::kanban;
pub(crate) use adk_engine::services::kanban_cards;
pub(crate) use adk_engine::services::maintenance;
pub(crate) use adk_engine::services::message_outbox_circuit_authority;
pub(crate) use adk_engine::services::message_outbox_recovery;
pub(crate) use adk_runtime::services::disk_monitor;
pub(crate) use adk_runtime::services::dispatch_gate;
pub(crate) use adk_runtime::services::git;
pub(crate) use adk_runtime::services::herdr_admission;
pub(crate) use adk_runtime::services::herdr_launch;
pub(crate) use adk_runtime::services::mcp_config;
pub(crate) use adk_runtime::services::memory;
pub(crate) use adk_runtime::services::message_outbox;
pub(crate) use adk_runtime::services::monitoring_store;
pub(crate) use adk_runtime::services::tui_input;
pub(crate) use adk_engine::services::onboarding;
pub(crate) use adk_engine::services::operator_connectors;
pub(crate) use adk_engine::services::pr_summary;
#[cfg(test)]
pub(crate) use adk_engine::services::queue;
pub(crate) use adk_engine::services::qwen;
pub(crate) use adk_engine::services::qwen_tmux_wrapper;
pub(crate) use adk_runtime::services::legacy_body_census;
pub(crate) use adk_runtime::services::opencode;
pub(crate) use adk_runtime::services::org_catalog;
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
#[cfg(test)]
pub(crate) use adk_runtime::services::provider_output_guard;
pub(crate) use adk_runtime::services::provider_teardown;
#[cfg(test)]
pub(crate) use adk_engine::services::recovery_defer;
pub(crate) use adk_engine::services::review_decision;
pub(crate) use adk_engine::services::routines;
pub(crate) use adk_engine::services::running_binary;
pub(crate) use adk_engine::services::scheduled_messages;
pub(crate) use adk_engine::services::scheduling;
pub(crate) use adk_engine::services::session_activity;
pub(crate) use adk_engine::services::session_resume;
pub(crate) use adk_engine::services::slo;
pub(crate) use adk_engine::services::stale_turn_reconciler;
#[cfg(test)]
pub(crate) use adk_engine::services::tmux_turn_liveness;
pub(crate) use adk_engine::services::tmux_wrapper;
pub(crate) use adk_runtime::services::release_source;
pub(crate) use adk_runtime::services::remote_stub;
pub(crate) use adk_runtime::services::resident_loops;
pub(crate) use adk_runtime::services::session_backend;
pub(crate) use adk_runtime::services::session_forwarding;
pub(crate) use adk_runtime::services::session_host;
pub(crate) use adk_runtime::services::settings;
pub(crate) use adk_runtime::services::stream_json_cli;
pub(crate) use adk_runtime::services::termination_audit;
pub(crate) use adk_runtime::services::tmux_common;
pub(crate) use adk_runtime::services::tmux_diagnostics;
pub(crate) use adk_engine::services::turn_cancel_finalizer;
#[cfg(test)]
pub(crate) use adk_engine::services::turn_cancel_queue_guard;
pub(crate) use adk_engine::services::turn_lifecycle;
pub(crate) use adk_engine::services::turn_orchestrator;
pub(crate) use adk_runtime::services::tui_prompt_control;
pub(crate) use adk_runtime::services::tui_prompt_dedupe;
pub(crate) use adk_runtime::services::tui_turn_state;
pub(crate) use adk_runtime::services::turn_host;
pub(crate) use adk_runtime::services::turn_summary_line;
pub(crate) use adk_runtime::services::session_identity_metadata;

#[cfg(test)]
#[path = "../../../src/services/krx_claude_tests.rs"]
pub(crate) mod krx_claude_tests;
#[cfg(test)]
#[path = "../../../src/services/krx_config_tests.rs"]
mod krx_config_tests;
#[cfg(test)]
#[path = "../../../src/services/krx_db_b_tests.rs"]
mod krx_db_b_tests;
#[cfg(test)]
#[path = "../../../src/services/krx_db_tests.rs"]
pub(crate) mod krx_db_tests;
#[cfg(all(test, unix))]
#[path = "../../../src/services/krx_db_unix_tests.rs"]
mod krx_db_unix_tests;
