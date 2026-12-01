// Detached experiment. Test code stays in the root source files.

#[cfg(test)]
use adk_engine::dispatch;
#[cfg(test)]
use adk_runtime::config;
#[cfg(test)]
use adk_runtime::config_live_reload;
#[cfg(test)]
use adk_runtime::credential;
#[cfg(test)]
use adk_runtime::db;
#[cfg(test)]
use adk_runtime::domain;
#[cfg(test)]
use adk_engine::engine;
#[cfg(test)]
use adk_engine::github;
#[cfg(test)]
use adk_runtime::error;
#[cfg(test)]
use adk_runtime::eventbus;
#[cfg(test)]
use adk_engine::api_caller_observability;
#[cfg(test)]
use adk_engine::app_state;
#[cfg(test)]
use adk_engine::kanban;
#[cfg(test)]
use adk_runtime::logging;
#[cfg(test)]
use adk_runtime::pipeline;
#[cfg(test)]
use adk_runtime::queue_contract;
#[cfg(test)]
use adk_runtime::receipt;
#[cfg(test)]
use adk_engine::reconcile;
#[cfg(test)]
use adk_runtime::runtime_layout;
#[cfg(test)]
use adk_engine::supervisor;
#[cfg(test)]
use adk_runtime::utils;
#[cfg(test)]
use adk_test_support::test_support;
#[cfg(test)]
use adk_runtime::{auto_queue_log, phase_gate};
#[cfg(test)]
use agentdesk::ke_assembly_test_host;
#[cfg(test)]
use agentdesk::krx_session_host_tests;

#[cfg(test)]
mod ke_engine_test_host {
    pub use agentdesk::__adk_upper_server_support::ke_engine_test_host::policy_engine;
}
#[cfg(test)]
mod services {
    pub mod discord {
        pub use adk_discord::services::discord::shared_data::SharedData;
        pub use adk_discord::services::discord::agentdesk_config;
        pub use adk_discord::services::discord::dispatch_policy;
        pub use agentdesk::__adk_upper_server_support::services::discord::health;
        pub use adk_discord::services::discord::herdr_terminate;
        pub use adk_discord::services::discord::host_defer_gate;
        pub use adk_discord::services::discord::host_teardown_gate;
        pub use adk_discord::services::discord::krx_session_host_test_host;
        pub use adk_discord::services::discord::outbound;
        pub use adk_discord::services::discord::prompt_builder;
        pub use adk_runtime::services::discord::runtime_store;
        pub use adk_runtime::services::discord::session_notice;
        pub use agentdesk::__adk_upper_server_support::services::discord::session_notice_delivery;
    }
    pub mod observability {
        pub use adk_runtime::services::observability::events;
        pub use adk_runtime::services::observability::idle_cleanup_preserved_count;
        pub use adk_runtime::services::observability::report_relay_signal_threshold_crossings_pg;
        pub use adk_runtime::services::observability::test_runtime_lock;
    }
    pub mod platform {
        pub use adk_runtime::services::platform::hostname_short;
        pub use adk_runtime::services::platform::tmux;
    }
    pub mod tui_o {
        pub use adk_runtime::services::tui_o::alarm;
        pub use agentdesk::__adk_upper_server_support::services::tui_o::cutover;
        pub use adk_runtime::services::tui_o::turn_mode;
        pub use adk_runtime::services::tui_o::writer;
    }
    pub use adk_runtime::services::agent_protocol;
    pub use adk_runtime::services::agent_recovery;
    pub use adk_engine::services::auto_queue;
    pub use adk_engine::services::campaign_execution;
    pub use adk_runtime::services::claude_tui;
    pub use adk_runtime::services::cluster;
    pub use adk_runtime::services::codex_tui;
    pub use adk_engine::services::decision_gate;
    pub use adk_runtime::services::dispatch_gate;
    pub use adk_engine::services::dispatched_sessions;
    pub use adk_engine::services::dispatches;
    pub use adk_runtime::services::git;
    pub use adk_engine::services::hang_forensics;
    pub use adk_engine::services::health_diagnostics;
    pub use adk_runtime::services::herdr_admission;
    pub use adk_engine::services::imsg_reply;
    pub use adk_engine::services::kanban_cards;
    pub use adk_runtime::services::legacy_body_census;
    pub use adk_engine::services::maintenance;
    pub use adk_runtime::services::memory;
    pub use adk_runtime::services::message_outbox;
    pub use adk_engine::services::message_outbox_circuit_authority;
    pub use adk_engine::services::message_outbox_recovery;
    pub use adk_runtime::services::process;
    pub use adk_runtime::services::process_boot;
    pub use adk_runtime::services::provider;
    pub use adk_runtime::services::provider_auth_profile;
    pub use adk_runtime::services::provider_hosting;
    pub use adk_engine::services::queue;
    pub use adk_engine::services::routines;
    pub use adk_engine::services::running_binary;
    pub use adk_engine::services::scheduled_messages;
    pub use adk_runtime::services::session_backend;
    pub use adk_runtime::services::session_forwarding;
    pub use adk_runtime::services::session_host;
    pub use adk_engine::services::session_resume;
    pub use adk_runtime::services::stream_json_cli;
    pub use adk_runtime::services::termination_audit;
    pub use adk_runtime::services::tmux_common;
    pub use adk_runtime::services::tui_prompt_dedupe;
    pub use adk_runtime::services::tui_turn_state;
    pub use adk_engine::services::turn_cancel_queue_guard;
    pub use adk_engine::services::turn_lifecycle;
    pub use adk_engine::services::turn_orchestrator;
}

#[cfg(test)]
#[path = ""]
mod server {
    use agentdesk::server::*;
    use std::sync::Arc;
    use crate::config::Config;
    use std::sync::OnceLock;
    use sqlx::Row;
    use crate::server::outbox_worker::claim::claim_pending_message_outbox_batch_pg;
    #[path = ""]
    mod dashboard_auth {
        use agentdesk::server::dashboard_auth::*;
        use std::sync::Arc;
        use axum::http::HeaderMap;
        use std::time::Instant;
        use axum::http::StatusCode;
        use axum::http::header;
        #[cfg(test)]
        #[path = "../../src/server/dashboard_auth/tests.rs"]
        mod tests;
    }
    #[path = ""]
    mod dashboard_provision {
        use agentdesk::server::dashboard_provision::*;
        agentdesk::__adk_upper_server_dashboard_provision_tests!();
    }
    #[cfg(test)]
    #[path = "../../src/server/database_fixture_invariant_tests.rs"]
    mod database_fixture_invariant_tests;
    #[path = ""]
    mod dto {
        use agentdesk::server::dto::*;
        #[path = ""]
        mod agents {
            use agentdesk::server::dto::agents::*;
            agentdesk::__adk_upper_server_dto_agents_tests!();
        }
        #[path = ""]
        mod dispatches {
            use agentdesk::server::dto::dispatches::*;
            agentdesk::__adk_upper_server_dto_dispatches_tests!();
        }
    }
    #[path = ""]
    mod issue_specs {
        use agentdesk::server::issue_specs::*;
        use serde_json::json;
        agentdesk::__adk_upper_server_issue_specs_tests!();
        agentdesk::__adk_upper_server_issue_specs_issue_specs_pg_tests!();
    }
    #[path = ""]
    mod maintenance {
        use agentdesk::server::maintenance::*;
        #[path = ""]
        mod storage_jobs {
            use agentdesk::server::maintenance::storage_jobs::*;
            agentdesk::__adk_upper_server_maintenance_storage_jobs_tests!();
        }
        agentdesk::__adk_upper_server_maintenance_registry_membership_tests!();
    }
    #[path = ""]
    mod multinode_regression {
        use agentdesk::server::multinode_regression::*;
        agentdesk::__adk_upper_server_multinode_regression_multinode_regression_pg_tests!();
    }
    #[path = ""]
    mod outbox_actionable_delivery {
        use agentdesk::server::outbox_actionable_delivery::*;
        use crate::server::PendingMessageOutboxRow;
        use sqlx::PgPool;
        #[path = ""]
        mod routine_incident {
            use agentdesk::server::outbox_actionable_delivery::routine_incident::*;
            agentdesk::__adk_upper_server_outbox_actionable_delivery_routine_incident_tests!();
        }
        #[cfg(test)]
        #[path = "../../src/server/outbox_actionable_delivery/routine_incident_pg_tests.rs"]
        mod routine_incident_pg_tests;
        agentdesk::__adk_upper_server_outbox_actionable_delivery_tests!();
    }
    #[path = ""]
    mod outbox_delivery_alert {
        use agentdesk::server::outbox_delivery_alert::*;
        use crate::server::PendingMessageOutboxRow;
        agentdesk::__adk_upper_server_outbox_delivery_alert_tests!();
    }
    #[path = ""]
    mod outbox_worker {
        use agentdesk::server::outbox_worker::*;
        use std::sync::Arc;
        use crate::services::discord::health::HealthRegistry;
        use sqlx::PgPool;
        use crate::server::drain_message_outbox_batch_once;
        #[cfg(test)]
        #[path = "../../src/server/outbox_worker/attachment_pg_tests.rs"]
        mod attachment_pg_tests;
        #[cfg(test)]
        #[path = "../../src/server/outbox_worker/session_notice_pg_tests.rs"]
        mod session_notice_pg_tests;
        agentdesk::__adk_upper_server_outbox_worker_origin_fixture!();
        #[cfg(test)]
        #[path = "../../src/server/outbox_worker/guard_retry_pg_tests.rs"]
        mod guard_retry_pg_tests;
    }
    #[path = ""]
    mod policy_tick_logging {
        use agentdesk::server::policy_tick_logging::*;
        agentdesk::__adk_upper_server_policy_tick_logging_tests!();
    }
    #[path = ""]
    mod rate_limit_sync {
        use agentdesk::server::rate_limit_sync::*;
        use crate::services::dispatch_gate;
        #[path = ""]
        mod backoff {
            use agentdesk::server::rate_limit_sync::backoff::*;
            use std::time::Duration;
            use std::time::Instant;
            agentdesk::__adk_upper_server_rate_limit_sync_backoff_tests!();
        }
        agentdesk::__adk_upper_server_rate_limit_sync_tests!();
    }
    #[path = ""]
    mod resource_locks {
        use agentdesk::server::resource_locks::*;
        use sqlx::PgPool;
        use serde_json::json;
        agentdesk::__adk_upper_server_resource_locks_resource_locks_pg_tests!();
    }
    #[path = ""]
    mod routes {
        use agentdesk::server::routes::*;
        #[cfg(test)]
        use std::sync::Arc;
        use axum::http::header::CONTENT_TYPE;
        #[cfg(all(test, unix))]
        use agents_turn_deliver::DELIVERY_PROBE_FOR_TEST;
        #[cfg(all(test, unix))]
        use agents_turn_deliver::DeliveryProbe;
        use crate::services::discord::health::HealthRegistry;
        use axum::response::IntoResponse;
        #[cfg(test)]
        use crate::engine::PolicyEngine;
        use axum::Router;
        #[cfg(test)]
        #[path = "../../src/server/routes/agent_input_tests.rs"]
        mod agent_input_tests;
        #[path = ""]
        mod agents {
            use agentdesk::server::routes::agents::*;
            use crate::server::routes::AppState;
            use axum::Json;
            use axum::extract::Path;
            use crate::services::provider::ProviderKind;
            use axum::extract::Query;
            use axum::extract::State;
            use axum::http::StatusCode;
            use crate::server::routes::agents::stop::stop_agent_turn;
            agentdesk::__adk_upper_server_routes_agents_tmux_relay_adoption_state_tests!();
            #[cfg(all(test, unix))]
            #[path = "../../src/server/routes/agents_host_guard_tests.rs"]
            mod host_guard_tests;
        }
        #[path = ""]
        mod agents_crud {
            use agentdesk::server::routes::agents_crud::*;
            use crate::server::routes::AppState;
            use crate::services::git::GitCommand;
            use axum::extract::Path;
            use axum::http::StatusCode;
            use serde_json::Value;
            use serde_json::json;
            agentdesk::__adk_upper_server_routes_agents_crud_restart_gate_tests!();
            agentdesk::__adk_upper_server_routes_agents_crud_config_secret_tests!();
            agentdesk::__adk_upper_server_routes_agents_crud_prompt_auto_commit_tests!();
        }
        #[path = ""]
        mod agents_input_result {
            use agentdesk::server::routes::agents_input_result::*;
            use crate::services::provider::ProviderKind;
            use axum::http::StatusCode;
            use serde_json::Value;
            use serde_json::json;
            #[cfg(test)]
            #[path = "../../src/server/routes/agents_input_result_tests.rs"]
            mod tests;
        }
        #[path = ""]
        mod agents_setup {
            use agentdesk::server::routes::agents_setup::*;
            use std::path::Path;
            use std::path::PathBuf;
            use crate::services::discord::agentdesk_config::load_agent_setup_config;
            #[cfg(test)]
            #[path = "../../src/server/routes/agents_setup_validation_tests.rs"]
            mod validation_tests;
            agentdesk::__adk_upper_server_routes_agents_setup_config_secret_tests!();
        }
        #[path = ""]
        mod agents_turn_deliver {
            use agentdesk::server::routes::agents_turn_deliver::*;
            use axum::body::Bytes;
            use crate::services::discord::health::HealthRegistry;
            use crate::domain::human_input::HumanInputDelivery;
            use crate::domain::human_input::HumanInputError;
            use axum::extract::Path;
            use axum::http::StatusCode;
            use serde_json::Value;
            use crate::services::imsg_reply;
            use serde_json::json;
            agentdesk::__adk_upper_server_routes_agents_turn_deliver_tests!();
            #[cfg(test)]
            #[path = "../../src/server/routes/agents_turn_deliver/pg_tests.rs"]
            mod pg_tests;
            #[cfg(all(test, unix))]
            #[path = "../../src/server/routes/agents_turn_deliver/agy_input_pg_tests.rs"]
            mod agy_input_pg_tests;
            #[cfg(all(test, unix))]
            #[path = "../../src/server/routes/agents_turn_deliver/legacy_origin_tests.rs"]
            mod legacy_origin_tests;
        }
        #[path = ""]
        mod agents_turn_target {
            use agentdesk::server::routes::agents_turn_target::*;
            use crate::services::provider::ProviderKind;
            use axum::http::StatusCode;
            agentdesk::__adk_upper_server_routes_agents_turn_target_tests!();
        }
        #[cfg(test)]
        #[path = "../../src/server/routes/api_transport_tests.rs"]
        mod api_transport_tests;
        #[path = ""]
        mod auth {
            use agentdesk::server::routes::auth::*;
            use std::net::SocketAddr;
            #[path = ""]
            mod tailnet_peer {
                use agentdesk::server::routes::auth::tailnet_peer::*;
                use axum::http::Method;
                use axum::extract::OriginalUri;
                use axum::extract::Request;
                use std::net::SocketAddr;
                #[cfg(test)]
                #[path = "../../src/server/routes/auth/tailnet_peer_tests.rs"]
                mod tests;
            }
            agentdesk::__adk_upper_server_routes_auth_tests!();
        }
        #[path = ""]
        mod campaigns {
            use agentdesk::server::routes::campaigns::*;
            use crate::server::routes::AppState;
            use axum::http::HeaderMap;
            use axum::http::StatusCode;
            use serde_json::Value;
            use crate::db::campaigns;
            use axum::http::header;
            use serde_json::json;
            agentdesk::__adk_upper_server_routes_campaigns_tests!("", "../../src/server/routes/campaigns/tests/patch_tests.rs");
        }
        #[path = ""]
        mod cluster {
            use agentdesk::server::routes::cluster::*;
            agentdesk::__adk_upper_server_routes_cluster_idle_kill_config_tests!();
        }
        #[cfg(test)]
        #[path = "../../src/server/routes/decisions_tests.rs"]
        mod decisions_tests;
        #[path = ""]
        mod departments {
            use agentdesk::server::routes::departments::*;
            use crate::error::AppError;
            use crate::error::ErrorCode;
            use axum::http::StatusCode;
            use serde_json::json;
            agentdesk::__adk_upper_server_routes_departments_tests!();
        }
        #[path = ""]
        mod discord {
            use agentdesk::server::routes::discord::*;
            use poise::serenity_prelude::ChannelId;
            use std::time::Duration;
            use crate::error::ErrorCode;
            use axum::http::StatusCode;
            use serde_json::Value;
            use serde_json::json;
            agentdesk::__adk_upper_server_routes_discord_tests!();
        }
        #[path = ""]
        mod dispatched_sessions {
            use agentdesk::server::routes::dispatched_sessions::*;
            use crate::server::routes::AppState;
            use crate::services::dispatched_sessions::DeleteSessionQuery;
            use axum::http::HeaderMap;
            use axum::Json;
            use crate::services::dispatched_sessions::KillTmuxOptions;
            use axum::extract::Path;
            use axum::extract::Query;
            use axum::extract::State;
            use axum::http::StatusCode;
            use crate::services::dispatched_sessions::force_kill_session_impl_with_reason;
            #[cfg(all(test, unix))]
            #[path = "../../src/server/routes/dispatched_sessions_tests.rs"]
            mod tests;
        }
        #[path = ""]
        mod dispatches {
            use agentdesk::server::routes::dispatches::*;
            #[path = ""]
            mod crud {
                use agentdesk::server::routes::dispatches::crud::*;
                use axum::Json;
                use axum::extract::Path;
                use axum::extract::State;
                use axum::http::StatusCode;
                use crate::server::routes::dispatches::UpdateDispatchBody;
                use serde_json::Value;
                use serde_json::json;
                agentdesk::__adk_upper_server_routes_dispatches_crud_status_conflict_tests!();
                agentdesk::__adk_upper_server_routes_dispatches_crud_tests!();
            }
        }
        #[path = ""]
        mod docs {
            use agentdesk::server::routes::docs::*;
            use crate::server::routes::docs::taxonomy::GROUP_NAMES;
            use axum::http::StatusCode;
            use serde_json::Value;
            use crate::server::routes::docs::inventory::all_endpoints;
            use crate::server::routes::docs::guides::api_friction_markers_body;
            use crate::server::routes::docs::taxonomy::categories_for_group;
            use crate::server::routes::docs::taxonomy::category_to_group;
            use crate::server::routes::docs::taxonomy::effective_category;
            use crate::server::routes::docs::guides::guide_index;
            use serde_json::json;
            #[path = ""]
            mod group_response {
                use agentdesk::server::routes::docs::group_response::*;
                use serde_json::Value;
                agentdesk::__adk_upper_server_routes_docs_group_response_tests!();
            }
            #[path = ""]
            mod inventory {
                use agentdesk::server::routes::docs::inventory::*;
                use crate::queue_contract::THREAD_GROUP_SERIAL_LANE_CONTRACT;
                #[cfg(test)]
                #[path = "../../src/server/routes/docs/inventory/endpoints_tests.rs"]
                mod endpoints;
            }
            #[cfg(test)]
            #[path = "../../src/server/routes/docs/snapshot_tests.rs"]
            mod snapshot_tests;
            agentdesk::__adk_upper_server_routes_docs_tests!();
        }
        #[path = ""]
        mod e2e_control {
            use agentdesk::server::routes::e2e_control::*;
            use crate::services::discord::e2e_control::DiscordFailureOperation;
            use poise::serenity_prelude::MessageId;
            use axum::http::StatusCode;
            use crate::services::discord::e2e_control;
            agentdesk::__adk_upper_server_routes_e2e_control_tests!();
        }
        #[path = ""]
        mod escalation {
            use agentdesk::server::routes::escalation::*;
            use crate::server::routes::AppState;
            use axum::Json;
            use axum::extract::State;
            use axum::http::StatusCode;
            use serde_json::json;
            agentdesk::__adk_upper_server_routes_escalation_manual_decision_gate_tests!();
            agentdesk::__adk_upper_server_routes_escalation_retired_settings_route_tests!();
        }
        #[path = ""]
        mod etag {
            use agentdesk::server::routes::etag::*;
            use axum::http::HeaderMap;
            use axum::http::HeaderValue;
            use axum::http::StatusCode;
            use axum::http::header;
            agentdesk::__adk_upper_server_routes_etag_tests!();
        }
        #[path = ""]
        mod github {
            use agentdesk::server::routes::github::*;
            use crate::error::AppError;
            use crate::server::routes::AppState;
            use axum::Json;
            use axum::extract::Path;
            use axum::extract::State;
            use axum::http::StatusCode;
            use crate::github;
            use serde_json::json;
            #[path = ""]
            mod issue_duplicate {
                use agentdesk::server::routes::github::issue_duplicate::*;
                use crate::services::decision_gate::DecisionGate;
                use std::time::Duration;
                #[cfg(test)]
                #[path = "../../src/server/routes/github/issue_duplicate_tests.rs"]
                mod tests;
            }
            agentdesk::__adk_upper_server_routes_github_tests!();
        }
        #[path = ""]
        mod health_api {
            use agentdesk::server::routes::health_api::*;
            use axum::http::header::AUTHORIZATION;
            use crate::server::routes::AppState;
            use poise::serenity_prelude::ChannelId;
            use axum::extract::ConnectInfo;
            use axum::http::HeaderMap;
            use axum::extract::Path;
            use crate::services::provider::ProviderKind;
            use crate::services::message_outbox::source_registry::SendCallerClass;
            use std::net::SocketAddr;
            use axum::http::StatusCode;
            use crate::services::discord::health;
            use crate::services::health_diagnostics;
            use crate::services::discord::outbound;
            use crate::server::routes::health_api::public_projection::public_health_json;
            #[cfg(test)]
            #[path = "../../src/server/routes/health_api/db_deadline_tests.rs"]
            mod db_deadline_tests;
            #[cfg(test)]
            #[path = "../../src/server/routes/health_api/host_guard_tests.rs"]
            mod host_guard_tests;
            #[cfg(all(test, unix))]
            #[path = "../../src/server/routes/health_api/presence_unknown_tests.rs"]
            mod presence_unknown_tests;
            #[path = ""]
            mod public_projection {
                use agentdesk::server::routes::health_api::public_projection::*;
                #[cfg(all(test, unix))]
                #[path = "../../src/server/routes/health_api/tui_output_readiness_tests.rs"]
                mod tui_output_readiness_tests;
                #[cfg(test)]
                #[path = "../../src/server/routes/health_api/test_instance_projection_tests.rs"]
                mod test_instance_projection_tests;
            }
            #[path = ""]
            mod response {
                use agentdesk::server::routes::health_api::response::*;
                #[cfg(test)]
                #[path = "../../src/server/routes/health_api/kv_gate_tests.rs"]
                mod kv_gate_tests;
                #[cfg(test)]
                #[path = "../../src/server/routes/health_api/boot_incarnation_tests.rs"]
                mod boot_incarnation_tests;
                #[cfg(test)]
                #[path = "../../src/server/routes/health_api/test_instance_response_tests.rs"]
                mod test_instance_response_tests;
            }
            #[path = ""]
            mod runtime_profile {
                use agentdesk::server::routes::health_api::runtime_profile::*;
                #[path = ""]
                mod managed_herdr {
                    use agentdesk::server::routes::health_api::runtime_profile::managed_herdr::*;
                    use serde_json::json;
                    #[cfg(all(test, unix))]
                    #[path = "../../src/server/routes/health_api/runtime_profile/managed_herdr_tests.rs"]
                    mod tests;
                }
                agentdesk::__adk_upper_server_routes_health_api_runtime_profile_tests!();
            }
            #[path = ""]
            mod session_repair {
                use agentdesk::server::routes::health_api::session_repair::*;
                use crate::services::health_diagnostics::ChannelSessionState;
                use axum::Json;
                use axum::http::StatusCode;
                use crate::services::discord::health;
                agentdesk::__adk_upper_server_routes_health_api_session_repair_tests!();
            }
            #[cfg(all(test, unix))]
            #[path = "../../src/server/routes/health_api/unread_tail_attribution_tests.rs"]
            mod unread_tail_attribution_tests;
            #[path = ""]
            mod writer_readiness {
                use agentdesk::server::routes::health_api::writer_readiness::*;
                use crate::services::agent_protocol::RuntimeHandoffKind;
                use crate::services::tui_o::cutover;
                use crate::services::tui_o::cutover::intake_route;
                use serde_json::json;
                agentdesk::__adk_upper_server_routes_health_api_writer_readiness_tests!();
            }
            #[cfg(test)]
            #[path = "../../src/server/routes/health_api/tests/mod.rs"]
            mod tests;
        }
        #[path = ""]
        mod imessage_input_notice {
            use agentdesk::server::routes::imessage_input_notice::*;
            #[cfg(test)]
            #[path = "../../src/server/routes/imessage_input_notice_display_tests.rs"]
            mod tests;
        }
        #[cfg(all(test, unix))]
        #[path = "../../src/server/routes/imessage_input_notice_tests.rs"]
        mod imessage_input_notice_tests;
        #[path = ""]
        mod kakao_calendar {
            use agentdesk::server::routes::kakao_calendar::*;
            use axum::http::HeaderMap;
            agentdesk::__adk_upper_server_routes_kakao_calendar_tests!();
        }
        #[path = ""]
        mod kanban {
            use agentdesk::server::routes::kanban::*;
            use crate::server::routes::AppState;
            use axum::http::HeaderMap;
            use axum::http::StatusCode;
            use serde_json::json;
            agentdesk::__adk_upper_server_routes_kanban_update_card_validation_tests!();
            #[cfg(test)]
            #[path = "../../src/server/routes/kanban_snapshot_tests.rs"]
            mod snapshot_tests;
            #[cfg(test)]
            #[path = "../../src/server/routes/kanban_list_view_tests.rs"]
            mod list_view_tests;
        }
        #[path = ""]
        mod memory_api {
            use agentdesk::server::routes::memory_api::*;
            use crate::server::routes::AppState;
            use axum::Json;
            use axum::extract::State;
            use axum::http::StatusCode;
            use serde_json::json;
            agentdesk::__adk_upper_server_routes_memory_api_request_body_tests!();
        }
        #[path = ""]
        mod message_outbox {
            use agentdesk::server::routes::message_outbox::*;
            use axum::extract::ConnectInfo;
            use std::net::SocketAddr;
            use axum::http::StatusCode;
            agentdesk::__adk_upper_server_routes_message_outbox_tests!();
        }
        #[path = ""]
        mod pipeline {
            use agentdesk::server::routes::pipeline::*;
            use crate::server::routes::AppState;
            use axum::Json;
            use axum::extract::Query;
            use axum::extract::State;
            use axum::http::StatusCode;
            use serde_json::json;
            #[cfg(test)]
            #[path = "../../src/server/routes/pipeline_stage_save_tests.rs"]
            mod stage_save_tests;
        }
        #[path = ""]
        mod pr_summary {
            use agentdesk::server::routes::pr_summary::*;
            use crate::error::AppError;
            use crate::error::ErrorCode;
            use axum::http::StatusCode;
            use serde_json::Value;
            use serde_json::json;
            agentdesk::__adk_upper_server_routes_pr_summary_tests!();
        }
        #[path = ""]
        mod prompt_audit {
            use agentdesk::server::routes::prompt_audit::*;
            use crate::domain::memory::AnchorRecord;
            use crate::server::routes::AppState;
            use axum::Json;
            use axum::extract::Path;
            use crate::services::provider::ProviderKind;
            use crate::db::provider_session_prompts::SessionPrompt;
            use axum::http::StatusCode;
            use crate::services::discord::prompt_builder::audit;
            use axum::http::header;
            use crate::db::prompt_manifests;
            use crate::db::provider_session_prompts;
            #[cfg(test)]
            #[path = "../../src/server/routes/prompt_audit/tests.rs"]
            mod tests;
        }
        #[path = ""]
        mod provider_auth_profiles {
            use agentdesk::server::routes::provider_auth_profiles::*;
            use std::collections::HashMap;
            use crate::domain::provider_auth_profile::ProfileBinding;
            use crate::services::provider::ProviderKind;
            use serde_json::Value;
            use serde_json::json;
            use crate::services::provider_auth_profile::login_tmux_session_name;
            use crate::services::provider_auth_profile::overlay_for_home;
            use crate::services::provider_auth_profile;
            use crate::services::provider_auth_profile::vendor_login_argv;
            agentdesk::__adk_upper_server_routes_provider_auth_profiles_tests!();
            #[cfg(all(test, unix))]
            #[path = "../../src/server/routes/provider_auth_profiles_identity_tests.rs"]
            mod identity_tests;
        }
        #[path = ""]
        mod queue_api {
            use agentdesk::server::routes::queue_api::*;
            use axum::body::Bytes;
            use axum::http::StatusCode;
            use serde_json::json;
            agentdesk::__adk_upper_server_routes_queue_api_cancel_force_tests!();
            agentdesk::__adk_upper_server_routes_queue_api_cancel_queue_preserve_pg_tests!();
            #[cfg(test)]
            #[path = "../../src/server/routes/queue_api_forwarding_tests.rs"]
            pub(crate) mod forwarding_tests;
        }
        #[path = ""]
        mod receipt {
            use agentdesk::server::routes::receipt::*;
            use std::sync::Arc;
            use std::time::Instant;
            use std::sync::atomic::Ordering;
            use axum::response::Response;
            use axum::http::StatusCode;
            use std::time::Duration as StdDuration;
            use crate::receipt;
            #[path = ""]
            mod single_flight {
                use agentdesk::server::routes::receipt::single_flight::*;
                use std::sync::Arc;
                agentdesk::__adk_upper_server_routes_receipt_single_flight_tests!();
            }
            agentdesk::__adk_upper_server_routes_receipt_tests!();
        }
        #[path = ""]
        mod review_verdict {
            use agentdesk::server::routes::review_verdict::*;
            #[path = ""]
            mod verdict_route {
                use agentdesk::server::routes::review_verdict::verdict_route::*;
                use crate::runtime_layout::is_valid_commit_sha;
                agentdesk::__adk_upper_server_routes_review_verdict_verdict_route_commit_validation_tests!();
            }
        }
        #[path = ""]
        mod reviews {
            use agentdesk::server::routes::reviews::*;
            use axum::http::StatusCode;
            use crate::server::routes::review_verdict::is_valid_commit_sha;
            agentdesk::__adk_upper_server_routes_reviews_recovery_commit_validation_tests!();
            agentdesk::__adk_upper_server_routes_reviews_decision_retention_pg_tests!();
        }
        #[path = ""]
        mod routines {
            use agentdesk::server::routes::routines::*;
            use crate::services::routines::execution_mode::StoredExecutionDefinition;
            use serde_json::Value;
            use crate::server::routes::routines::handlers::attach_routine;
            use crate::server::routes::routines::handlers::kill_routine_session;
            use crate::server::routes::routines::handlers::patch_routine;
            use crate::server::routes::routines::handlers::reset_routine_session;
            #[path = ""]
            mod audit {
                use agentdesk::server::routes::routines::audit::*;
                use crate::services::routines::DeleteRoutineResult;
                agentdesk::__adk_upper_server_routes_routines_audit_tests!();
            }
            #[cfg(test)]
            #[path = "../../src/server/routes/routines/execution_mode_http_tests.rs"]
            mod execution_mode_http_tests;
            #[path = ""]
            mod handlers {
                use agentdesk::server::routes::routines::handlers::*;
                use crate::services::routines::store::RoutineRecord;
                use serde_json::Value;
                use serde_json::json;
                agentdesk::__adk_upper_server_routes_routines_handlers_list_item_tests!();
            }
            #[path = ""]
            mod helpers {
                use agentdesk::server::routes::routines::helpers::*;
                use crate::error::ErrorCode;
                use axum::http::StatusCode;
                agentdesk::__adk_upper_server_routes_routines_helpers_tests!();
            }
            #[path = ""]
            mod responses {
                use agentdesk::server::routes::routines::responses::*;
                use crate::services::routines::DeleteRoutineResult;
                use crate::error::ErrorCode;
                use axum::http::StatusCode;
                agentdesk::__adk_upper_server_routes_routines_responses_tests!();
            }
            agentdesk::__adk_upper_server_routes_routines_tests!();
        }
        #[cfg(test)]
        #[path = "../../src/server/routes/runtime_profile_tests.rs"]
        mod runtime_profile_tests;
        #[cfg(test)]
        #[cfg(unix)]
        #[path = "../../src/server/routes/herdr_legacy_tests.rs"]
        mod herdr_legacy_tests;
        #[path = ""]
        mod scheduled_messages {
            use agentdesk::server::routes::scheduled_messages::*;
            use crate::server::routes::scheduled_messages::image_input::CreateScheduledMessageBody;
            use chrono::Duration;
            use serde_json::Value as JsonValue;
            use crate::db::scheduled_messages::NewScheduledMessage;
            use axum::http::StatusCode;
            use chrono::Utc;
            use crate::db::scheduled_messages as db;
            use serde_json::json;
            use crate::server::routes::scheduled_messages::create::validate_create;
            #[path = ""]
            mod discord_mentions {
                use agentdesk::server::routes::scheduled_messages::discord_mentions::*;
                use crate::db::scheduled_messages as db;
                agentdesk::__adk_upper_server_routes_scheduled_messages_discord_mentions_tests!();
            }
            #[path = ""]
            mod image_input {
                use agentdesk::server::routes::scheduled_messages::image_input::*;
                use serde_json::Value as JsonValue;
                use base64::engine::general_purpose::STANDARD;
                use crate::server::routes::scheduled_messages::StatusCode;
                use base64::Engine as _;
                use crate::services::discord::outbound::image_format;
                #[cfg(test)]
                #[path = "../../src/server/routes/scheduled_messages/image_activation_tests.rs"]
                mod tests;
                #[cfg(test)]
                #[path = "../../src/server/routes/scheduled_messages/image_json_error_tests.rs"]
                mod json_error_tests;
            }
            #[path = ""]
            mod provider_targets {
                use agentdesk::server::routes::scheduled_messages::provider_targets::*;
                use crate::services::scheduled_messages::provider_targets::ScheduledProviderTargetsBody;
                agentdesk::__adk_upper_server_routes_scheduled_messages_provider_targets_tests!();
            }
            #[cfg(test)]
            #[path = "../../src/server/routes/scheduled_messages/postgres_tests.rs"]
            mod postgres_tests;
            agentdesk::__adk_upper_server_routes_scheduled_messages_tests!();
        }
        #[path = ""]
        mod server_campaigns {
            use agentdesk::server::routes::server_campaigns::*;
            use crate::server::routes::AppState;
            use crate::domain::campaign::model::CampaignState;
            use crate::domain::campaign::model::Command;
            use crate::domain::campaign::model::CommandEnvelope;
            use axum::Json;
            use axum::http::StatusCode;
            use chrono::Utc;
            use serde_json::Value;
            use protocol::body;
            use crate::services::campaign_execution::commands;
            use protocol::id;
            use serde_json::json;
            use crate::db::server_campaigns as store;
            use crate::services::campaign_execution::view;
            #[cfg(test)]
            #[path = "../../src/server/routes/server_campaigns/http_tests.rs"]
            mod http_tests;
            #[cfg(test)]
            #[path = "../../src/server/routes/server_campaigns/decision_tests.rs"]
            mod decision_tests;
        }
        #[path = ""]
        mod session_evidence {
            use agentdesk::server::routes::session_evidence::*;
            use crate::server::routes::AppState;
            use axum::extract::Path;
            use axum::extract::State;
            #[cfg(all(test, unix))]
            #[path = "../../src/server/routes/session_evidence_tests.rs"]
            mod tests;
        }
        #[path = ""]
        mod skills_manifest_audit {
            use agentdesk::server::routes::skills_manifest_audit::*;
            use std::collections::BTreeSet;
            use std::path::PathBuf;
            use serde_json::json;
            use crate::server::routes::skills_api::skill_roots;
            #[cfg(test)]
            #[path = "../../src/server/routes/skills_manifest_audit_tests.rs"]
            mod tests;
        }
        #[path = ""]
        mod stats {
            use agentdesk::server::routes::stats::*;
            use crate::server::routes::AppState;
            use sqlx::PgPool;
            agentdesk::__adk_upper_server_routes_stats_memento_feedback_stats_pg_tests!();
        }
        #[path = ""]
        mod transcript_rotation {
            use agentdesk::server::routes::transcript_rotation::*;
            use crate::server::routes::AppState;
            use poise::serenity_prelude::ChannelId;
            use crate::services::turn_orchestrator::queued_head::v2::rotation::Handoff;
            use crate::domain::provider::ProviderKind;
            use crate::services::turn_orchestrator::QueuePersistenceContext;
            use axum::extract::Request;
            use axum::http::StatusCode;
            use axum::http::header;
            use serde_json::json;
            #[cfg(test)]
            #[path = "../../src/server/routes/transcript_rotation/rotation_tests.rs"]
            mod rotation_tests;
        }
        #[path = ""]
        mod herdr_terminate {
            use agentdesk::server::routes::herdr_terminate::*;
            use crate::services::discord::herdr_terminate::OperatorTerminate;
            use std::net::SocketAddr;
            use axum::http::StatusCode;
            use serde_json::Value;
            use serde_json::json;
            use crate::services::discord::herdr_terminate::terminate_registered_herdr;
            #[cfg(test)]
            #[path = "../../src/server/routes/herdr_terminate_tests.rs"]
            pub(super) mod tests;
        }
        #[cfg(test)]
        #[path = "../../src/server/routes/tests/auto_queue_preflight_harness_tests.rs"]
        mod auto_queue_preflight_harness_tests;
        #[cfg(test)]
        #[path = "../../src/server/routes/auto_queue_admission_pg_tests.rs"]
        mod auto_queue_admission_pg_tests;
        #[cfg(test)]
        #[path = "../../src/server/routes/auto_queue_lifecycle_pg_tests.rs"]
        mod auto_queue_lifecycle_pg_tests;
        agentdesk::__adk_upper_server_routes_audit_explicit_auth_routes_tests!();
        agentdesk::__adk_upper_server_routes_bind_security_tests!();
    }
    #[path = ""]
    mod startup_preflight {
        use agentdesk::server::startup_preflight::*;
        agentdesk::__adk_upper_server_startup_preflight_tests!();
    }
    #[path = ""]
    mod task_dispatch_claims {
        use agentdesk::server::task_dispatch_claims::*;
        use crate::config::ClusterConfig;
        use crate::config::ClusterSemaphoreConfig;
        use chrono::DateTime;
        use sqlx::PgPool;
        use chrono::Utc;
        use serde_json::Value;
        use crate::server::task_dispatch_claims::config_read::claim_task_dispatches;
        use serde_json::json;
        #[path = ""]
        mod config_read {
            use agentdesk::server::task_dispatch_claims::config_read::*;
            use sqlx::PgPool;
            #[cfg(all(test, unix))]
            #[path = "../../src/server/task_dispatch_claims/config_read_tests.rs"]
            mod config_read_tests;
        }
        #[cfg(test)]
        #[path = "../../src/server/task_dispatch_claims_replay_tests.rs"]
        mod replay_tests;
        agentdesk::__adk_upper_server_task_dispatch_claims_task_dispatch_claims_pg_tests!();
    }
    #[path = ""]
    mod test_phase_runs {
        use agentdesk::server::test_phase_runs::*;
        agentdesk::__adk_upper_server_test_phase_runs_tests!();
    }
    #[path = ""]
    mod web_surface {
        use agentdesk::server::web_surface::*;
        use std::path::Path;
        use axum::Router;
        use axum::http::header;
        #[path = ""]
        mod host_allowlist {
            use agentdesk::server::web_surface::host_allowlist::*;
            use std::sync::Arc;
            use crate::config::Config;
            use std::time::Duration;
            use std::time::Instant;
            agentdesk::__adk_upper_server_web_surface_host_allowlist_tests!();
        }
        #[cfg(test)]
        #[path = "../../src/server/web_surface/tests.rs"]
        mod tests;
    }
    #[path = ""]
    mod worker_recovery {
        use agentdesk::server::worker_recovery::*;
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        use std::sync::atomic::AtomicUsize;
        use std::time::Duration;
        use tokio::time::Instant;
        use std::sync::atomic::Ordering;
        use crate::server::worker_registry::WorkerRestartBudget;
        use crate::server::worker_registry::WorkerSpec;
        agentdesk::__adk_upper_server_worker_recovery_tests!();
        agentdesk::__adk_upper_server_worker_recovery_windows_contract!();
    }
    #[path = ""]
    mod worker_registry {
        use agentdesk::server::worker_registry::*;
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        use crate::services::cluster::node_registry::ClusterRuntime;
        use crate::config::Config;
        use std::time::Duration;
        use crate::services::discord::health::HealthRegistry;
        use std::sync::atomic::Ordering;
        use sqlx::PgPool;
        use crate::engine::PolicyEngine;
        #[path = ""]
        mod registry {
            use agentdesk::server::worker_registry::registry::*;
            #[cfg(all(test, unix))]
            #[path = "../../src/server/worker_registry/outbox_slot_reset_pg_tests.rs"]
            mod outbox_slot_reset_pg_tests;
        }
        agentdesk::__adk_upper_server_worker_registry_leader_takeover_tests!();
    }
    #[path = ""]
    mod ws {
        use agentdesk::server::ws::*;
        agentdesk::__adk_upper_server_ws_ws_auth_gate_tests!();
    }
    agentdesk::__adk_upper_server_policy_tick_schedule_tests!();
    agentdesk::__adk_upper_server_rate_limit_header_tests!();
    agentdesk::__adk_upper_server_claude_oauth_usage_tests!();
    agentdesk::__adk_upper_server_message_outbox_retry_tests!();
    agentdesk::__adk_upper_server_control_plane_auth_tests!();
}
