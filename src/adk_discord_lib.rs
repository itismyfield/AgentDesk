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

pub(crate) use adk_engine::ui;
pub(crate) use adk_runtime::config;
pub(crate) use adk_runtime::config_live_reload;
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
    pub(crate) use adk_engine::services::agents;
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
    pub(crate) use adk_engine::services::{decision_gate, project_engine, routines};
    pub(crate) use adk_runtime::services::agent_identity;
    pub(crate) use adk_runtime::services::agent_protocol;
    pub(crate) use adk_runtime::services::agy_acp;
    pub(crate) use adk_runtime::services::channel_roles;
    pub(crate) use adk_runtime::services::claude;
    #[cfg(any(test, feature = "test-support"))]
    pub use adk_runtime::services::claude_command;
    pub(crate) use adk_runtime::services::mcp_config;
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
    #[cfg(any(test, feature = "test-support"))]
    pub use adk_runtime::services::tui_prompt_control;
    pub(crate) use adk_runtime::services::tui_prompt_dedupe;
    pub(crate) use adk_runtime::services::tui_turn_state;
    pub(crate) use adk_runtime::services::turn_host;
    pub(crate) use adk_runtime::services::turn_summary_line;

    pub mod discord {

        pub(crate) use adk_engine::services::discord::internal_api;
        use adk_engine::services::discord::recovery_known_ids;
        use adk_engine::services::discord::synthetic_headless_message_id;
        use adk_engine::services::discord::tmux_error_detect;
        pub mod session_identity;
        pub(crate) use adk_runtime::services::org_schema;
        pub(crate) use adk_runtime::services::response_sanitizer;
        pub use adk_runtime::services::runtime_store;
        pub(crate) use adk_runtime::services::session_notice;
        pub(super) use adk_runtime::services::session_transition;
        use adk_runtime::services::tui_task_card;
        #[cfg(any(test, feature = "test-support"))]
        pub use shared_data::test_fixture::{
            make_shared_data_for_tests, make_shared_data_for_tests_with_storage,
        };

        pub mod a2ui;
        pub mod admin_host_guard;
        pub mod commands {
            use super::model_catalog::effort_capability;
            pub const SESSION_CLEARED_RESPONSE: &str = "세션을 초기화했어요.";
            pub mod config {
                use super::super::model_catalog::launch::{
                    replaces_own_effort, resolve_model_for_turn, same_model_override,
                };
                use super::super::{ProviderKind, SharedData};
                use channel::{channel_target, session_reset_required_for_model_change};
                use std::sync::Arc;
                pub mod channel;
                pub mod effort;
                pub mod provider_settings;
            }
            pub mod control {
                use clear_report::ClearReport;
                use provider_reset::resolve_session_key_for_clear;
                pub mod clear_report;
                pub mod clear_teardown {
                    #[cfg(unix)]
                    pub mod clear_end_record;
                    pub mod execution_cleanup;
                    #[cfg(unix)]
                    pub mod resume_fence;
                }
                #[cfg(unix)]
                pub mod native {
                    #[cfg(any(test, feature = "test-support"))]
                    tokio::task_local! {
                        pub static AFTER_CLEAR_CAPTURE: std::cell::Cell<Option<futures::future::BoxFuture<'static, ()>>>;
                    }
                    pub mod settlement;
                }
                pub mod provider_reset;
            }
            pub mod diagnostics {
                pub mod reports;
                mod session_details;
            }
            #[cfg(unix)]
            pub mod effort_restart {
                pub mod intent;
                pub mod notice;
            }
            pub mod node {
                use crate::db::channel_home_preferences::{self as homes, WriteOutcome};
                use crate::domain::provider::ProviderKind;
                use choice::*;
                pub mod choice;
                pub mod movement;
            }
            #[cfg(unix)]
            pub mod restart {
                use super::super::bot_runtime::Error;
                pub mod hosted;
            }
            pub mod session {
                pub mod resume_key;
            }
            pub mod session_owner;
            pub mod system_prompt {
                use super::super::{ProviderKind, bot_runtime::Error};
                pub mod reconstruct;
            }
            pub mod tui_passthrough {
                use super::super::{ProviderKind, SharedData};
                pub const COMPACT: &str = "/compact";
                pub fn prompt_ready_timeout_notice(provider: &ProviderKind) -> String {
                    let name = COMPACT;
                    let provider = provider.display_name();
                    format!(
                        "{name} 명령을 전달하지 않았습니다. {provider}의 입력 준비를 기다리다 시간이 초과됐습니다. 자동 재시도하지 않으니 현재 작업이 끝난 뒤 {name} 명령을 다시 실행해 주세요."
                    )
                }

                pub fn live_session_required_notice(provider: &ProviderKind) -> String {
                    let provider = provider.display_name();
                    let name = COMPACT;
                    format!(
                        "{name} needs a live {provider} session for this channel. Start or resume the {provider} session first."
                    )
                }

                #[cfg(unix)]
                pub mod compact;
                pub mod hosted_settings;
            }
        }
        pub mod decisions {
            pub mod images;
            pub mod recommendation;
            pub mod requester;
            pub mod runtime;
        }
        pub mod gateway_holder;
        pub mod health {
            pub(crate) use adk_engine::services::discord::health::*;
            pub mod boot_hold;
            pub mod e2e_cells;
            pub mod provider_reasons;
            pub mod recovery {
                pub mod self_watchdog;
            }
            pub mod redaction;
            pub mod relay_snapshot;
            pub mod role_expected;
            pub mod session_enrichment;
            pub mod snapshot {
                pub mod status;
            }
            pub mod transcript_binding_stall;
            pub mod turn_deliver {
                use super::super::{ProviderKind, SharedData};
                pub mod preflight;
            }
        }
        pub mod restart_report;
        pub mod restart_terminal_proof;
        pub mod router {
            pub mod enqueue_loss;
            pub mod intake_dispatch {
                use crate::services::cluster::intake_router_hook::{
                    IntakeBlockedReason, TransientIntake,
                };
                use crate::services::discord::queue_io::transport::IntakeDeps;
                pub mod custody_notice_delay;
                pub mod policy_channel;
                pub mod replay_admission;
            }
            pub mod intake_queue_transaction;
            pub mod message_handler {
                use super::super::adk_session::build_adk_session_key;
                use super::super::session_runtime::resolve_channel_category;
                use super::super::session_runtime::{
                    WorktreeInfo, create_git_worktree, detect_worktree_conflict,
                };
                use super::super::shared_state::{ChannelCache, TurnIo};
                use super::super::turn_finalizer::execution_context::ExecutionContext;
                use super::super::*;
                use super::response_format::{
                    build_race_requeued_intervention, wrap_user_prompt_with_author,
                };
                use crate::services::agent_protocol::RuntimeHandoffKind;
                use std::sync::mpsc;
                pub mod attachments {
                    use super::super::super::settings::channel_upload_dir;
                    use crate::services::cluster::attachment_transfer::uploads::Upload;
                    pub mod busy_inject;
                }
                pub mod input_payload;
                pub mod intake_turn {
                    use super::super::super::bot_runtime::Error;
                    use super::provider_isolation::restore_live_tui_provider_session_from_binding;
                    use super::*;
                    pub mod claim_bootstrap;
                    #[cfg(unix)]
                    pub mod owned_busy {
                        use crate::domain::ids::ChannelId;
                        use crate::services::claude_tui::busy_inject::Screen;
                        use crate::services::discord::queue_io::input_owner::{
                            drive::Front, effect,
                        };
                        use crate::services::provider::ProviderKind;
                        use crate::services::turn_host::TurnHost;
                        use crate::services::turn_orchestrator::ChannelMailboxHandle;
                        pub mod dead_bound;
                        pub mod missing_watch;
                    }
                    pub mod race_loss;
                    pub mod replay_start;
                    pub mod retry_prompt;
                    pub mod session_preparation;
                }
                pub mod latency_spans;
                #[cfg(unix)]
                pub mod live_tui_binding;
                pub mod provider_dispatch {
                    pub mod owner_input {
                        #[cfg(unix)]
                        pub mod busy_source;
                        #[cfg(unix)]
                        pub mod pending_attached;
                    }
                }
                pub mod provider_isolation;
                pub mod recorded_admission;
                pub mod tui_followup;
                pub mod turn_context;
                pub mod turn_lifecycle;
                pub mod unverified_thread_resume;
                pub mod writer_turn;
            }
            pub mod response_format;
        }
        pub mod runtime_bootstrap {
            pub mod boot_sigterm;
            pub mod commit_latch;
            pub mod instance;
            pub mod intake_delivery_sweep;
            pub mod native_input;
            pub mod orphan_recovery;
            pub mod queued_recovery_held;
            pub mod restored_state;
            pub mod session_gc;
        }
        pub mod shared_memory;
        pub mod startup_doctor;
        pub mod tui_prompt_relay {
            use super::session_notice::injected_prompt_policy;
            pub mod hook_observer;
            pub mod scheduled_prompt;
            #[cfg(unix)]
            pub mod session_rotation_settle;
            pub mod slash_command_output;
        }
        pub mod adk_session;
        pub mod agentdesk_config;
        pub mod agy_delivery;
        pub mod bot_runtime;
        pub mod bot_settings_state;
        pub mod command_audit;
        pub mod discord_io;
        pub mod e2e_channels;
        #[cfg(unix)]
        pub mod external_adopt;
        #[cfg(test)]
        #[path = "mod_tests/followup_retry_requeue_tests.rs"]
        pub mod followup_retry_requeue_tests;
        pub mod formatting;
        pub mod gateway;
        pub mod gateway_tenure;
        #[cfg(test)]
        #[path = "mod_tests/global_active_counter_tests.rs"]
        pub mod global_active_counter_tests;
        pub mod global_stop;
        pub mod grant_fence;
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
        #[cfg(any(unix, test, feature = "test-support"))]
        pub mod session_owner_port;
        #[cfg(unix)]
        pub mod session_termination;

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
        #[cfg(any(test, feature = "test-support"))]
        pub(super) use crate::services::discord::health::state::session::CoreState;
        use crate::services::provider::{CancelToken, ProviderKind};
        use crate::services::turn_orchestrator::ChannelMailboxHandle;
        #[cfg(any(test, feature = "test-support"))]
        pub(super) use crate::services::turn_orchestrator::ChannelMailboxRegistry;
        use crate::services::turn_orchestrator::HasPendingSoftQueueResult;
        pub(super) use crate::services::turn_orchestrator::Intervention;
        use crate::services::turn_orchestrator::{
            ActiveTurnKind, CancelActiveTurnResult, CancelQueuedMessageResult,
            ChannelMailboxSnapshot, QueueExitEvent, QueueExitKind,
        };
        #[cfg(any(test, feature = "test-support"))]
        pub use crate::ui::ai_screen::{HistoryItem, HistoryType};
        pub(super) use bot_runtime::Data;
        #[cfg(any(test, feature = "test-support"))]
        pub use bot_runtime::advance_last_message_checkpoint;
        #[cfg(any(test, feature = "test-support"))]
        pub use bot_runtime::check_deferred_restart;
        #[cfg(any(test, feature = "test-support"))]
        pub use bot_runtime::increment_counter;

        #[cfg(all(any(test, feature = "test-support"), target_os = "linux"))]
        pub use bot_runtime::mark_reconcile_complete_for_test;
        pub(in crate::services::discord) use bot_runtime::saturating_decrement_counter;
        pub(in crate::services::discord) use bot_runtime::saturating_decrement_global_active;
        use bot_settings_state::CHANNEL_ROSTER_MAX_USERS;
        pub(super) use bot_settings_state::DiscordBotSettings;
        pub(super) use bot_settings_state::ModelPickerPendingState;
        pub(super) use bot_settings_state::UserRecord;
        use discord_io::rate_limit_wait;
        pub use discord_io::{send_file_to_channel, send_message_to_channel};
        pub(in crate::services::discord) use mailbox_finish::mailbox_clear_recovery_marker;
        #[cfg(any(test, feature = "test-support"))]
        pub use mailbox_finish::{
            mailbox_clear_channel, mailbox_finish_judged_turn, mailbox_finish_turn,
            mailbox_finish_turn_if_matches,
        };
        #[cfg(any(test, feature = "test-support"))]
        pub use mailbox_ops::mailbox_enqueue_intervention;
        use mailbox_ops::mailbox_snapshot;
        #[cfg(any(test, feature = "test-support"))]
        use mailbox_ops::mailbox_try_start_turn;
        #[cfg(any(unix, test, feature = "test-support"))]
        pub(crate) use session_owner_port::SESSION_OWNER_PORT;

        use crate::domain::ids::{ChannelId, MessageId, UserId};
        use poise::serenity_prelude as serenity;
        pub(crate) use prompt_builder::DispatchProfile;
        pub(in crate::services::discord) use queue_dispatch::MailboxEnqueueOutcome;
        use queue_dispatch::persistence_context as queue_persistence_context;
        use queue_exit::apply_queue_exit_feedback;
        #[cfg(any(test, feature = "test-support"))]
        pub use queue_exit::queue_exit_feedback_emoji;
        pub(crate) use queue_io::decision_drain;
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
        pub(crate) use shared_data::SharedData;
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
