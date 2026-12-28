use crate::services::discord::health::state::EngineRuntime;
use adk_discord::services::discord::adk_session;
#[path = "."]
pub(crate) mod admin_host_guard {
    pub(crate) use adk_discord::services::discord::admin_host_guard::*;
    #[cfg(all(test, unix))]
    #[path = "admin_host_guard_tests.rs"]
    pub(crate) mod tests;
}
pub(crate) mod agent_handoff;
pub(crate) use adk_discord::services::discord::command_audit;
#[cfg(unix)]
pub(crate) use adk_discord::services::discord::external_adopt;
pub(crate) use adk_discord::services::discord::id_bridge;
use adk_discord::services::discord::previous_provider_session;
pub(crate) use adk_discord::services::discord::session_locator;
#[cfg(unix)]
pub(crate) use adk_discord::services::discord::session_termination;
pub(crate) use adk_discord::services::discord::{agentdesk_config, agy_delivery};
mod catch_up;
#[cfg(all(test, unix))]
pub(crate) mod session_locator_fixture_test_support;
use adk_discord::services::discord::thread_api;
pub(crate) mod commands;
#[cfg(unix)]
pub(crate) use commands::stop::run_hosted_agent_stop;
pub(crate) mod chat_cards;
pub(crate) mod decision_forums;
pub(crate) mod decisions;
pub(crate) mod delegation_card;
use adk_discord::services::discord::discord_io;
use adk_discord::services::discord::e2e_channels;
pub(crate) use adk_discord::services::discord::turn_admission;
pub(crate) mod e2e_control;
pub(crate) use adk_discord::services::discord::formatting;
pub use adk_discord::services::discord::gateway_tenure;
use adk_discord::services::discord::global_stop;
pub(crate) mod health;
pub(crate) use adk_discord::services::discord::host_defer_gate;
pub(crate) use adk_discord::services::discord::host_key_derivation;
#[cfg(test)]
pub(crate) mod host_teardown_fixture_test_host;
pub(crate) use adk_discord::services::discord::host_teardown_gate;
pub(crate) use adk_discord::services::discord::http;
use adk_discord::services::discord::mailbox_finish;
use adk_discord::services::discord::mailbox_probe;
pub(crate) use adk_discord::services::discord::model_catalog;
pub(crate) use adk_engine::services::discord::internal_api;
mod model_picker_interaction;
pub(crate) use adk_runtime::services::org_schema;
#[cfg(test)]
pub(crate) mod org_writer;
#[cfg(unix)]
use adk_discord::services::discord::official_range;
pub(crate) use adk_discord::services::discord::outbound;
mod picker_components;
pub(crate) use adk_discord::services::discord::prompt_builder;
use adk_discord::services::discord::queue_dispatch;
pub(crate) use adk_discord::services::discord::queue_io;
use adk_discord::services::discord::queue_marker;
use adk_discord::services::discord::queue_reactions;
use formatting::text_reply;
mod reaction_cleanup;
use adk_discord::services::discord::reaction_lifecycle;

use adk_discord::services::discord::relay_health;
use adk_engine::services::discord::recovery_known_ids;
pub(crate) use adk_runtime::services::response_sanitizer;
mod sidecar_interaction;
use adk_discord::services::discord::gateway_holder;
pub(crate) use adk_discord::services::discord::pg_wakeup;
use adk_discord::services::discord::receipt_settle;
pub(crate) use adk_discord::services::discord::recovery_engine;
#[cfg(test)]
pub(crate) use receipt_settle::settle_v2_drops;
#[path = "."]
pub(crate) mod restart_report {
    pub(crate) use adk_discord::services::discord::restart_report::*;
    #[cfg(test)]
    #[path = "restart_report_tests.rs"]
    mod tests;
}
pub(crate) use adk_discord::services::discord::restart_terminal_proof;
mod router;
pub(crate) mod runtime_bootstrap;
mod safety_refusal;
use adk_discord::services::discord::safety_refusal_card;
use adk_discord::services::discord::skills_scan;
pub(crate) use adk_discord::services::discord::startup_doctor;
use adk_discord::services::discord::turn_presence;
mod user_pairing;
pub use adk_runtime::services::runtime_store;
#[cfg(all(test, unix))]
pub(crate) use runtime_bootstrap::routine_gateway_for_test;
#[cfg(unix)]
mod session_choice;
pub(crate) use adk_discord::services::discord::session_identity;
use adk_discord::services::discord::session_idle_cleanup;
use adk_discord::services::discord::session_runtime;
pub(crate) use adk_discord::services::discord::settings;
use adk_discord::services::discord::shared_state;
pub(super) use adk_runtime::services::session_transition;
#[cfg(test)]
mod stall_recovery {
    mod ke_queue_tests;
    #[cfg(unix)]
    mod ke_queue_unix_tests;
}
use adk_discord::services::discord::status_panel_orphan_store;
pub(crate) use adk_runtime::services::session_notice;
pub(crate) mod session_notice_delivery;
use adk_discord::services::discord::task_notification_delivery;
#[cfg(unix)]
mod subagent_card;
pub(in crate::services::discord) use adk_discord::services::discord::task_supervisor;
#[cfg(test)]
pub(crate) use adk_discord::services::discord::test_fixtures;
use adk_engine::services::discord::synthetic_headless_message_id;
#[cfg(all(test, unix))]
pub(crate) use test_fixtures::{
    RestGuardForTest, gateway_context_for_test, input_mailbox_for_test, input_queue_path_for_test,
    ready_gateway_for_test, rest_for_test,
};

use adk_discord::services::discord::turn_completion_events;
#[cfg(all(test, unix))]
use adk_discord::services::discord::turn_end_wip_warning;

#[cfg(test)]
mod dl_misc_test_host;
#[cfg(all(test, unix))]
mod dl_misc_unix_test_host;
#[cfg(test)]
mod dl_recovery_engine_test_host;
#[cfg(test)]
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
pub(crate) use adk_discord::services::discord::krx_session_host_test_host;
#[cfg(test)]
pub(crate) use adk_discord::services::discord::krx_tui_o_test_host;
#[cfg(any(unix, test))]
use adk_discord::services::discord::session_owner_port;
use adk_discord::services::discord::turn_retirement;
#[cfg(any(unix, test))]
pub(crate) use session_owner_port::SESSION_OWNER_PORT;
mod tui_prompt_relay;
pub(crate) use crate::services::turn_orchestrator::HeadlessTurnStartError;
use adk_discord::services::discord::turn_finalizer;
use adk_discord::services::discord::turn_stop;
use adk_discord::services::discord::turn_view_reconciler;
pub(crate) use adk_discord::services::discord::zombie_foreground_release;
pub(in crate::services::discord) use catch_up::catch_up_missed_messages;
#[cfg(test)]
pub(in crate::services::discord) use mailbox_finish::mailbox_finish_cancelled_turn;
#[cfg(test)]
pub(in crate::services::discord) use mailbox_finish::mailbox_finish_turn;
#[cfg(test)]
pub(in crate::services::discord) use mailbox_finish::mailbox_finish_turn_if_matches;
pub(in crate::services::discord) use mailbox_finish::{
    MailboxLookup, mailbox_clear_channel, mailbox_clear_recovery_marker,
    mailbox_finish_cancelled_turn_on, mailbox_finish_judged_turn, unavailable_finish_turn_result,
};
pub(in crate::services::discord) use mailbox_probe::{
    channel_runs_turn, mailbox_has_blocking_active_turn_or_unreachable, settled_turn_channels,
    settled_turn_channels_by, settlement_holds_turn_or_unreadable,
};
pub(in crate::services::discord) use outbound::bot_http::RuntimeHttpCache;
pub(crate) use queue_io::decision_drain;
pub(crate) use queue_io::input_owner::ingress::takes_start as owner_takes_start;
#[cfg(all(test, unix))]
pub(crate) use queue_io::input_owner::ingress::{
    execution as owner_execution_for_test, installed as input_owner_installed_for_test,
};
#[cfg(all(test, unix))]
pub(crate) use queue_io::input_owner::origin::Execution as OwnerExecutionForTest;
#[cfg(all(test, unix))]
pub(crate) use queue_io::input_owner::{
    drive as owner_drive_for_test, effect as owner_effect_for_test,
    held_watch as owner_held_watch_for_test,
};
#[cfg(unix)]
pub(crate) use recovery_engine::session_reader::local_reconnect_health as session_reconnect_health;
#[cfg(all(test, unix))]
pub(crate) use router::TurnKind;
#[cfg(test)]
pub(crate) use router::execute_intake_turn_core;
pub(in crate::services) use shared_state::DispatchRoutingState;
pub(in crate::services) use shared_state::RestartLifecycle;
pub(in crate::services) use shared_state::SessionOverrideState;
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

use crate::domain::ids::{ChannelId, MessageId, UserId};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::ui::ai_screen::{HistoryItem, HistoryType};
use adk_session::{build_adk_session_key, derive_adk_session_info};
use formatting::truncate_str;
use poise::serenity_prelude as serenity;
use prompt_builder::build_system_prompt_with_manifest;
pub(in crate::services::discord) use prompt_builder::load_channel_recent_context;
pub(in crate::services::discord) use queue_dispatch::MailboxEnqueueOutcome;
use settings::{channel_upload_dir, cleanup_old_uploads, direct_role_binding, load_bot_settings};
pub(super) use skills_scan::scan_skills;

pub(crate) use prompt_builder::{DispatchProfile, PromptProfiles};

#[cfg(test)]
use crate::services::turn_orchestrator::QueuePersistenceContext;
pub(super) use crate::services::turn_orchestrator::{
    ChannelMailboxRegistry, Intervention, InterventionMode,
};
use crate::services::turn_orchestrator::{ChannelMailboxSnapshot, FinishTurnResult};
pub use discord_io::{send_file_to_channel, send_message_to_channel};
pub(crate) use settings::direct_role_binding as direct_channel_role_binding;
pub use settings::{
    load_discord_bot_launch_configs, resolve_discord_bot_provider, resolve_discord_token_by_hash,
};
pub(in crate::services::discord) use turn_admission::{
    is_allowed_turn_sender, strip_monitor_auto_turn_origin,
};

use adk_discord::services::discord::bot_runtime;
use bot_runtime::DEFERRED_RESTART_POLL_INTERVAL;
pub(super) use bot_runtime::Data;
pub(super) use bot_runtime::Error;
use bot_runtime::RESTART_REPORT_FLUSH_INTERVAL;
use bot_runtime::UPLOAD_CLEANUP_INTERVAL;
use bot_runtime::UPLOAD_MAX_AGE;
pub(in crate::services::discord) use bot_runtime::advance_last_message_checkpoint;
#[cfg(test)]
pub(super) use bot_runtime::check_deferred_restart;
pub(in crate::services::discord) use bot_runtime::increment_global_active;
pub(super) use bot_runtime::mark_reconcile_complete;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use bot_runtime::mark_reconcile_complete_for_test;
pub(in crate::services::discord) use bot_runtime::saturating_decrement_global_active;
pub(super) use formatting::Context;
pub(in crate::services::discord) use synthetic_headless_message_id::is_internal_message_id;
pub(in crate::services::discord) use synthetic_headless_message_id::is_synthetic_headless_message_id_raw;

pub(in crate::services::discord) use recovery_known_ids::recovery_known_arms_and_ids;

pub(in crate::services::discord) use queue_io::{
    schedule_deferred_idle_queue_kickoff, schedule_deferred_idle_queue_kickoff_immediate,
    spawn_turn_completion_idle_queue_listener,
};

#[cfg(test)]
pub(crate) use session_runtime::resume_launch_state_for_tests;

#[cfg(test)]
use session_runtime::rebind_channel_session;
use session_runtime::{
    DiscordSession, RuntimeChannelBindingStatus, WorktreeInfo, auto_restore_session,
    auto_restore_session_force, bootstrap_thread_session, create_git_worktree,
    detect_worktree_conflict, provider_handles_channel, resolve_channel_category,
    resolve_is_dm_channel, resolve_reusable_worktree, resolve_runtime_channel_binding_status,
    resolve_thread_parent, synthetic_thread_channel_name,
};

use adk_discord::services::discord::bot_settings_state;
pub(super) use bot_settings_state::DiscordBotSettings;
pub(super) use bot_settings_state::ModelPickerPendingState;

pub(super) use crate::services::discord::health::state::session::CoreState;

use adk_discord::services::discord::shared_data;
#[cfg(test)]
pub(crate) use router::test_fixture::make_shared_data_for_tests;
#[cfg(test)]
pub(super) use router::test_fixture::make_shared_data_for_tests_with_barrier;
#[cfg(test)]
pub(crate) use router::test_fixture::make_shared_data_for_tests_with_storage;
pub(crate) use shared_data::SharedData;

#[cfg(test)]
use queue_dispatch::persistence_context as queue_persistence_context;

use adk_discord::services::discord::mailbox_ops;
use mailbox_ops::mailbox_enqueue_intervention;
use mailbox_ops::mailbox_restart_drain_all;
use mailbox_ops::mailbox_snapshot;
use mailbox_ops::mailbox_try_start_turn;
#[cfg(test)]
use mailbox_ops::mailbox_try_start_turn_kinded;

use adk_discord::services::discord::mailbox_stop;
use mailbox_stop::mailbox_cancel_active_turn;

#[cfg(all(test, unix))]
pub(in crate::services::discord) use adk_discord::services::discord::queue_exit::queue_exit_feedback_emoji;

use queue_dispatch::kickoff::kickoff_idle_queues;

use discord_io::rate_limit_wait;
use settings::{check_auth, check_owner};
