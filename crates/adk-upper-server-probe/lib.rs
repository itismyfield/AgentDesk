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
pub(crate) mod ke_engine_test_host {
    pub use agentdesk::__adk_upper_server_support::ke_engine_test_host::policy_engine;
}
#[cfg(test)]
pub(crate) mod services {
    pub mod discord {
        pub use adk_discord::services::discord::shared_data::SharedData;
        pub use adk_discord::services::discord::agentdesk_config;
        pub use adk_discord::services::discord::dispatch_policy;
        pub use agentdesk::__adk_upper_server_support::services::discord::e2e_control;
        pub use agentdesk::__adk_upper_server_support::services::discord::health;
        pub use adk_discord::services::discord::herdr_terminate;
        pub use adk_discord::services::discord::host_defer_gate;
        pub use agentdesk::__adk_upper_server_support::services::discord::host_teardown_fixture_test_host;
        pub use adk_discord::services::discord::host_teardown_gate;
        pub use adk_discord::services::discord::krx_session_host_test_host;
        pub use agentdesk::__adk_upper_server_support::services::discord::make_shared_data_for_tests;
        pub use adk_discord::services::discord::outbound;
        pub use adk_discord::services::discord::prompt_builder;
        pub use agentdesk::__adk_upper_server_support::services::discord::relay_recovery;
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
pub(crate) mod server {
    pub(crate) use agentdesk::server::*;
    pub(crate) use std::sync::Arc;
    pub(crate) use crate::config::Config;
    pub(crate) use std::sync::OnceLock;
    pub(crate) use sqlx::PgPool;
    pub(crate) use sqlx::Row;
    pub(crate) use crate::server::outbox_worker::claim::claim_pending_message_outbox_batch_pg;
    #[path = ""]
    pub(crate) mod dashboard_auth {
        pub(crate) use agentdesk::server::dashboard_auth::*;
        pub(crate) use std::sync::Arc;
        pub(crate) use axum::http::HeaderMap;
        pub(crate) use std::time::Instant;
        pub(crate) use axum::http::StatusCode;
        pub(crate) use axum::http::header;
        #[cfg(test)]
        #[path = "../../src/server/dashboard_auth/tests.rs"]
        mod tests;
    }
    #[path = ""]
    pub(crate) mod dashboard_provision {
        pub(crate) use agentdesk::server::dashboard_provision::*;
        agentdesk::__adk_upper_server_dashboard_provision_tests!();
    }
    #[cfg(test)]
    #[path = "../../src/server/database_fixture_invariant_tests.rs"]
    mod database_fixture_invariant_tests;
    #[path = ""]
    pub(crate) mod dto {
        pub(crate) use agentdesk::server::dto::*;
        #[path = ""]
        pub(crate) mod agents {
            pub(crate) use agentdesk::server::dto::agents::*;
            agentdesk::__adk_upper_server_dto_agents_tests!();
        }
        #[path = ""]
        pub(crate) mod dispatches {
            pub(crate) use agentdesk::server::dto::dispatches::*;
            agentdesk::__adk_upper_server_dto_dispatches_tests!();
        }
    }
    #[path = ""]
    pub(crate) mod issue_specs {
        pub(crate) use agentdesk::server::issue_specs::*;
        pub(crate) use serde_json::json;
        agentdesk::__adk_upper_server_issue_specs_tests!();
        agentdesk::__adk_upper_server_issue_specs_issue_specs_pg_tests!();
    }
    #[path = ""]
    pub(crate) mod maintenance {
        pub(crate) use agentdesk::server::maintenance::*;
        pub(crate) use agentdesk::server::maintenance::MaintenanceJob;
        #[path = ""]
        pub(crate) mod storage_jobs {
            pub(crate) use agentdesk::server::maintenance::storage_jobs::*;
            pub(crate) use agentdesk::server::maintenance::MaintenanceJob;
            agentdesk::__adk_upper_server_maintenance_storage_jobs_tests!();
        }
        agentdesk::__adk_upper_server_maintenance_registry_membership_tests!();
    }
    #[path = ""]
    pub(crate) mod multinode_regression {
        pub(crate) use agentdesk::server::multinode_regression::*;
        agentdesk::__adk_upper_server_multinode_regression_multinode_regression_pg_tests!();
    }
    #[path = ""]
    pub(crate) mod outbox_actionable_delivery {
        pub(crate) use agentdesk::server::outbox_actionable_delivery::*;
        pub(crate) use crate::server::PendingMessageOutboxRow;
        pub(crate) use sqlx::PgPool;
        #[path = ""]
        pub(crate) mod routine_incident {
            pub(crate) use agentdesk::server::outbox_actionable_delivery::routine_incident::*;
            agentdesk::__adk_upper_server_outbox_actionable_delivery_routine_incident_tests!();
        }
        #[cfg(test)]
        #[path = "../../src/server/outbox_actionable_delivery/routine_incident_pg_tests.rs"]
        mod routine_incident_pg_tests;
        agentdesk::__adk_upper_server_outbox_actionable_delivery_tests!();
    }
    #[path = ""]
    pub(crate) mod outbox_delivery_alert {
        pub(crate) use agentdesk::server::outbox_delivery_alert::*;
        pub(crate) use crate::server::PendingMessageOutboxRow;
        agentdesk::__adk_upper_server_outbox_delivery_alert_tests!();
    }
    #[path = ""]
    pub(crate) mod outbox_worker {
        pub(crate) use agentdesk::server::outbox_worker::*;
        pub(crate) use std::sync::Arc;
        pub(crate) use crate::services::discord::health::HealthRegistry;
        pub(crate) use sqlx::PgPool;
        pub(crate) use crate::server::drain_message_outbox_batch_once;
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
    pub(crate) mod policy_tick_logging {
        pub(crate) use agentdesk::server::policy_tick_logging::*;
        agentdesk::__adk_upper_server_policy_tick_logging_tests!();
    }
    #[path = ""]
    pub(crate) mod rate_limit_sync {
        pub(crate) use agentdesk::server::rate_limit_sync::*;
        pub(crate) use crate::services::dispatch_gate;
        #[path = ""]
        pub(crate) mod backoff {
            pub(crate) use agentdesk::server::rate_limit_sync::backoff::*;
            pub(crate) use std::time::Duration;
            pub(crate) use std::time::Instant;
            agentdesk::__adk_upper_server_rate_limit_sync_backoff_tests!();
        }
        agentdesk::__adk_upper_server_rate_limit_sync_tests!();
    }
    #[path = ""]
    pub(crate) mod resource_locks {
        pub(crate) use agentdesk::server::resource_locks::*;
        pub(crate) use sqlx::PgPool;
        pub(crate) use serde_json::json;
        agentdesk::__adk_upper_server_resource_locks_resource_locks_pg_tests!();
    }
    #[path = ""]
    pub(crate) mod routes {
        pub(crate) use agentdesk::server::routes::*;
        #[cfg(test)]
        pub(crate) use std::sync::Arc;
        pub(crate) use crate::server::routes::ExplicitAuthMutationRoute as AuthRoute;
        pub(crate) use axum::http::header::CONTENT_TYPE;
        #[cfg(all(test, unix))]
        pub(crate) use agents_turn_deliver::DELIVERY_PROBE_FOR_TEST;
        #[cfg(all(test, unix))]
        pub(crate) use agents_turn_deliver::DeliveryProbe;
        pub(crate) use crate::services::discord::health::HealthRegistry;
        pub(crate) use axum::response::IntoResponse;
        #[cfg(test)]
        pub(crate) use crate::engine::PolicyEngine;
        pub(crate) use axum::Router;
        #[cfg(test)]
        #[path = "../../src/server/routes/agent_input_tests.rs"]
        mod agent_input_tests;
        #[path = ""]
        pub(crate) mod agents {
            pub(crate) use agentdesk::server::routes::agents::*;
            pub(crate) use crate::server::routes::AppState;
            pub(crate) use axum::Json;
            pub(crate) use axum::extract::Path;
            pub(crate) use crate::services::provider::ProviderKind;
            pub(crate) use axum::extract::Query;
            pub(crate) use axum::extract::State;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use crate::server::routes::agents::stop::stop_agent_turn;
            agentdesk::__adk_upper_server_routes_agents_tmux_relay_adoption_state_tests!();
            #[cfg(all(test, unix))]
            #[path = "../../src/server/routes/agents_host_guard_tests.rs"]
            mod host_guard_tests;
        }
        #[path = ""]
        pub(crate) mod agents_crud {
            pub(crate) use agentdesk::server::routes::agents_crud::*;
            pub(crate) use crate::server::routes::AppState;
            pub(crate) use crate::services::git::GitCommand;
            pub(crate) use axum::extract::Path;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use serde_json::Value;
            pub(crate) use serde_json::json;
            agentdesk::__adk_upper_server_routes_agents_crud_restart_gate_tests!();
            agentdesk::__adk_upper_server_routes_agents_crud_config_secret_tests!();
            agentdesk::__adk_upper_server_routes_agents_crud_prompt_auto_commit_tests!();
        }
        #[path = ""]
        pub(crate) mod agents_input_result {
            pub(crate) use agentdesk::server::routes::agents_input_result::*;
            pub(crate) use crate::services::provider::ProviderKind;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use serde_json::Value;
            pub(crate) use serde_json::json;
            #[cfg(test)]
            #[path = "../../src/server/routes/agents_input_result_tests.rs"]
            mod tests;
        }
        #[path = ""]
        pub(crate) mod agents_setup {
            pub(crate) use agentdesk::server::routes::agents_setup::*;
            pub(crate) use std::path::Path;
            pub(crate) use std::path::PathBuf;
            pub(crate) use crate::services::discord::agentdesk_config::load_agent_setup_config;
            #[cfg(test)]
            #[path = "../../src/server/routes/agents_setup_validation_tests.rs"]
            mod validation_tests;
            agentdesk::__adk_upper_server_routes_agents_setup_config_secret_tests!();
        }
        #[path = ""]
        pub(crate) mod agents_turn_deliver {
            pub(crate) use agentdesk::server::routes::agents_turn_deliver::*;
            pub(crate) use axum::body::Bytes;
            pub(crate) use crate::services::discord::health::HealthRegistry;
            pub(crate) use crate::domain::human_input::HumanInputDelivery;
            pub(crate) use crate::domain::human_input::HumanInputError;
            pub(crate) use axum::extract::Path;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use serde_json::Value;
            pub(crate) use crate::services::imsg_reply;
            pub(crate) use serde_json::json;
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
        pub(crate) mod agents_turn_target {
            pub(crate) use agentdesk::server::routes::agents_turn_target::*;
            pub(crate) use crate::services::provider::ProviderKind;
            pub(crate) use axum::http::StatusCode;
            agentdesk::__adk_upper_server_routes_agents_turn_target_tests!();
        }
        #[cfg(test)]
        #[path = "../../src/server/routes/api_transport_tests.rs"]
        mod api_transport_tests;
        #[path = ""]
        pub(crate) mod auth {
            pub(crate) use agentdesk::server::routes::auth::*;
            pub(crate) use std::net::SocketAddr;
            #[path = ""]
            pub(crate) mod tailnet_peer {
                pub(crate) use agentdesk::server::routes::auth::tailnet_peer::*;
                pub(crate) use axum::http::Method;
                pub(crate) use axum::extract::OriginalUri;
                pub(crate) use axum::extract::Request;
                pub(crate) use std::net::SocketAddr;
                #[cfg(test)]
                #[path = "../../src/server/routes/auth/tailnet_peer_tests.rs"]
                mod tests;
            }
            agentdesk::__adk_upper_server_routes_auth_tests!();
        }
        #[path = ""]
        pub(crate) mod campaigns {
            pub(crate) use agentdesk::server::routes::campaigns::*;
            pub(crate) use crate::server::routes::AppState;
            pub(crate) use axum::http::HeaderMap;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use serde_json::Value;
            pub(crate) use crate::db::campaigns;
            pub(crate) use axum::http::header;
            pub(crate) use serde_json::json;
            agentdesk::__adk_upper_server_routes_campaigns_tests!("", "../../src/server/routes/campaigns/tests/patch_tests.rs");
        }
        #[path = ""]
        pub(crate) mod cluster {
            pub(crate) use agentdesk::server::routes::cluster::*;
            agentdesk::__adk_upper_server_routes_cluster_idle_kill_config_tests!();
        }
        #[cfg(test)]
        #[path = "../../src/server/routes/decisions_tests.rs"]
        mod decisions_tests;
        #[path = ""]
        pub(crate) mod departments {
            pub(crate) use agentdesk::server::routes::departments::*;
            pub(crate) use crate::error::AppError;
            pub(crate) use crate::error::ErrorCode;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use serde_json::json;
            agentdesk::__adk_upper_server_routes_departments_tests!();
        }
        #[path = ""]
        pub(crate) mod discord {
            pub(crate) use agentdesk::server::routes::discord::*;
            pub(crate) use poise::serenity_prelude::ChannelId;
            pub(crate) use std::time::Duration;
            pub(crate) use crate::error::ErrorCode;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use serde_json::Value;
            pub(crate) use serde_json::json;
            agentdesk::__adk_upper_server_routes_discord_tests!();
        }
        #[path = ""]
        pub(crate) mod dispatched_sessions {
            pub(crate) use agentdesk::server::routes::dispatched_sessions::*;
            pub(crate) use crate::server::routes::AppState;
            pub(crate) use crate::services::dispatched_sessions::DeleteSessionQuery;
            pub(crate) use axum::http::HeaderMap;
            pub(crate) use axum::Json;
            pub(crate) use crate::services::dispatched_sessions::KillTmuxOptions;
            pub(crate) use axum::extract::Path;
            pub(crate) use axum::extract::Query;
            pub(crate) use axum::extract::State;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use crate::services::dispatched_sessions::force_kill_session_impl_with_reason;
            #[cfg(all(test, unix))]
            #[path = "../../src/server/routes/dispatched_sessions_tests.rs"]
            mod tests;
        }
        #[path = ""]
        pub(crate) mod dispatches {
            pub(crate) use agentdesk::server::routes::dispatches::*;
            #[path = ""]
            pub(crate) mod crud {
                pub(crate) use agentdesk::server::routes::dispatches::crud::*;
                pub(crate) use axum::Json;
                pub(crate) use axum::extract::Path;
                pub(crate) use axum::extract::State;
                pub(crate) use axum::http::StatusCode;
                pub(crate) use crate::server::routes::dispatches::UpdateDispatchBody;
                pub(crate) use serde_json::Value;
                pub(crate) use serde_json::json;
                agentdesk::__adk_upper_server_routes_dispatches_crud_status_conflict_tests!();
                agentdesk::__adk_upper_server_routes_dispatches_crud_tests!();
            }
        }
        #[path = ""]
        pub(crate) mod docs {
            pub(crate) use agentdesk::server::routes::docs::*;
            pub(crate) use crate::server::routes::docs::taxonomy::GROUP_NAMES;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use serde_json::Value;
            pub(crate) use crate::server::routes::docs::inventory::all_endpoints;
            pub(crate) use crate::server::routes::docs::guides::api_friction_markers_body;
            pub(crate) use crate::server::routes::docs::taxonomy::categories_for_group;
            pub(crate) use crate::server::routes::docs::taxonomy::category_to_group;
            pub(crate) use crate::server::routes::docs::taxonomy::effective_category;
            pub(crate) use crate::server::routes::docs::guides::guide_index;
            pub(crate) use serde_json::json;
            #[path = ""]
            pub(crate) mod group_response {
                pub(crate) use agentdesk::server::routes::docs::group_response::*;
                pub(crate) use serde_json::Value;
                agentdesk::__adk_upper_server_routes_docs_group_response_tests!();
            }
            #[path = ""]
            pub(crate) mod inventory {
                pub(crate) use agentdesk::server::routes::docs::inventory::*;
                pub(crate) use crate::queue_contract::THREAD_GROUP_SERIAL_LANE_CONTRACT;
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
        pub(crate) mod e2e_control {
            pub(crate) use agentdesk::server::routes::e2e_control::*;
            pub(crate) use crate::services::discord::e2e_control::DiscordFailureOperation;
            pub(crate) use poise::serenity_prelude::MessageId;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use crate::services::discord::e2e_control;
            agentdesk::__adk_upper_server_routes_e2e_control_tests!();
        }
        #[path = ""]
        pub(crate) mod escalation {
            pub(crate) use agentdesk::server::routes::escalation::*;
            pub(crate) use crate::server::routes::AppState;
            pub(crate) use axum::Json;
            pub(crate) use axum::extract::State;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use serde_json::json;
            agentdesk::__adk_upper_server_routes_escalation_manual_decision_gate_tests!();
            agentdesk::__adk_upper_server_routes_escalation_retired_settings_route_tests!();
        }
        #[path = ""]
        pub(crate) mod etag {
            pub(crate) use agentdesk::server::routes::etag::*;
            pub(crate) use axum::http::HeaderMap;
            pub(crate) use axum::http::HeaderValue;
            pub(crate) use axum::response::IntoResponse;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use axum::http::header;
            agentdesk::__adk_upper_server_routes_etag_tests!();
        }
        #[path = ""]
        pub(crate) mod github {
            pub(crate) use agentdesk::server::routes::github::*;
            pub(crate) use crate::error::AppError;
            pub(crate) use crate::server::routes::AppState;
            pub(crate) use axum::Json;
            pub(crate) use axum::extract::Path;
            pub(crate) use axum::extract::State;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use crate::github;
            pub(crate) use serde_json::json;
            #[path = ""]
            pub(crate) mod issue_duplicate {
                pub(crate) use agentdesk::server::routes::github::issue_duplicate::*;
                pub(crate) use crate::services::decision_gate::DecisionGate;
                pub(crate) use std::time::Duration;
                #[cfg(test)]
                #[path = "../../src/server/routes/github/issue_duplicate_tests.rs"]
                mod tests;
            }
            agentdesk::__adk_upper_server_routes_github_tests!();
        }
        #[path = ""]
        pub(crate) mod health_api {
            pub(crate) use agentdesk::server::routes::health_api::*;
            pub(crate) use axum::http::header::AUTHORIZATION;
            pub(crate) use crate::server::routes::AppState;
            pub(crate) use poise::serenity_prelude::ChannelId;
            pub(crate) use axum::extract::ConnectInfo;
            pub(crate) use axum::http::HeaderMap;
            pub(crate) use axum::extract::Path;
            pub(crate) use crate::services::provider::ProviderKind;
            pub(crate) use crate::services::message_outbox::source_registry::SendCallerClass;
            pub(crate) use std::net::SocketAddr;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use crate::services::discord::health;
            pub(crate) use crate::services::health_diagnostics;
            pub(crate) use crate::services::discord::outbound;
            pub(crate) use crate::server::routes::health_api::public_projection::public_health_json;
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
            pub(crate) mod public_projection {
                pub(crate) use agentdesk::server::routes::health_api::public_projection::*;
                #[cfg(all(test, unix))]
                #[path = "../../src/server/routes/health_api/tui_output_readiness_tests.rs"]
                mod tui_output_readiness_tests;
                #[cfg(test)]
                #[path = "../../src/server/routes/health_api/test_instance_projection_tests.rs"]
                mod test_instance_projection_tests;
            }
            #[path = ""]
            pub(crate) mod response {
                pub(crate) use agentdesk::server::routes::health_api::response::*;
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
            pub(crate) mod runtime_profile {
                pub(crate) use agentdesk::server::routes::health_api::runtime_profile::*;
                #[path = ""]
                pub(crate) mod managed_herdr {
                    pub(crate) use agentdesk::server::routes::health_api::runtime_profile::managed_herdr::*;
                    pub(crate) use serde_json::json;
                    #[cfg(all(test, unix))]
                    #[path = "../../src/server/routes/health_api/runtime_profile/managed_herdr_tests.rs"]
                    mod tests;
                }
                agentdesk::__adk_upper_server_routes_health_api_runtime_profile_tests!();
            }
            #[path = ""]
            pub(crate) mod session_repair {
                pub(crate) use agentdesk::server::routes::health_api::session_repair::*;
                pub(crate) use crate::services::health_diagnostics::ChannelSessionState;
                pub(crate) use axum::response::IntoResponse;
                pub(crate) use axum::Json;
                pub(crate) use axum::http::StatusCode;
                pub(crate) use crate::services::discord::health;
                agentdesk::__adk_upper_server_routes_health_api_session_repair_tests!();
            }
            #[cfg(all(test, unix))]
            #[path = "../../src/server/routes/health_api/unread_tail_attribution_tests.rs"]
            mod unread_tail_attribution_tests;
            #[path = ""]
            pub(crate) mod writer_readiness {
                pub(crate) use agentdesk::server::routes::health_api::writer_readiness::*;
                pub(crate) use crate::services::agent_protocol::RuntimeHandoffKind;
                pub(crate) use crate::services::tui_o::cutover;
                pub(crate) use crate::services::tui_o::cutover::intake_route;
                pub(crate) use serde_json::json;
                agentdesk::__adk_upper_server_routes_health_api_writer_readiness_tests!();
            }
            #[cfg(test)]
            #[path = "../../src/server/routes/health_api/tests/mod.rs"]
            mod tests;
        }
        #[path = ""]
        pub(crate) mod imessage_input_notice {
            pub(crate) use agentdesk::server::routes::imessage_input_notice::*;
            #[cfg(test)]
            #[path = "../../src/server/routes/imessage_input_notice_display_tests.rs"]
            mod tests;
        }
        #[cfg(all(test, unix))]
        #[path = "../../src/server/routes/imessage_input_notice_tests.rs"]
        mod imessage_input_notice_tests;
        #[path = ""]
        pub(crate) mod kakao_calendar {
            pub(crate) use agentdesk::server::routes::kakao_calendar::*;
            pub(crate) use axum::http::HeaderMap;
            agentdesk::__adk_upper_server_routes_kakao_calendar_tests!();
        }
        #[path = ""]
        pub(crate) mod kanban {
            pub(crate) use agentdesk::server::routes::kanban::*;
            pub(crate) use crate::server::routes::AppState;
            pub(crate) use axum::http::HeaderMap;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use serde_json::json;
            agentdesk::__adk_upper_server_routes_kanban_update_card_validation_tests!();
            #[cfg(test)]
            #[path = "../../src/server/routes/kanban_snapshot_tests.rs"]
            mod snapshot_tests;
            #[cfg(test)]
            #[path = "../../src/server/routes/kanban_list_view_tests.rs"]
            mod list_view_tests;
        }
        #[path = ""]
        pub(crate) mod memory_api {
            pub(crate) use agentdesk::server::routes::memory_api::*;
            pub(crate) use crate::server::routes::AppState;
            pub(crate) use axum::Json;
            pub(crate) use axum::extract::State;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use serde_json::json;
            agentdesk::__adk_upper_server_routes_memory_api_request_body_tests!();
        }
        #[path = ""]
        pub(crate) mod message_outbox {
            pub(crate) use agentdesk::server::routes::message_outbox::*;
            pub(crate) use axum::extract::ConnectInfo;
            pub(crate) use std::net::SocketAddr;
            pub(crate) use axum::http::StatusCode;
            agentdesk::__adk_upper_server_routes_message_outbox_tests!();
        }
        #[path = ""]
        pub(crate) mod pipeline {
            pub(crate) use agentdesk::server::routes::pipeline::*;
            pub(crate) use crate::server::routes::AppState;
            pub(crate) use axum::Json;
            pub(crate) use axum::extract::Query;
            pub(crate) use axum::extract::State;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use serde_json::json;
            #[cfg(test)]
            #[path = "../../src/server/routes/pipeline_stage_save_tests.rs"]
            mod stage_save_tests;
        }
        #[path = ""]
        pub(crate) mod pr_summary {
            pub(crate) use agentdesk::server::routes::pr_summary::*;
            pub(crate) use crate::error::AppError;
            pub(crate) use crate::error::ErrorCode;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use serde_json::Value;
            pub(crate) use serde_json::json;
            agentdesk::__adk_upper_server_routes_pr_summary_tests!();
        }
        #[path = ""]
        pub(crate) mod prompt_audit {
            pub(crate) use agentdesk::server::routes::prompt_audit::*;
            pub(crate) use crate::domain::memory::AnchorRecord;
            pub(crate) use crate::server::routes::AppState;
            pub(crate) use axum::Json;
            pub(crate) use axum::extract::Path;
            pub(crate) use crate::services::provider::ProviderKind;
            pub(crate) use crate::db::provider_session_prompts::SessionPrompt;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use crate::services::discord::prompt_builder::audit;
            pub(crate) use axum::http::header;
            pub(crate) use crate::db::prompt_manifests;
            pub(crate) use crate::db::provider_session_prompts;
            #[cfg(test)]
            #[path = "../../src/server/routes/prompt_audit/tests.rs"]
            mod tests;
        }
        #[path = ""]
        pub(crate) mod provider_auth_profiles {
            pub(crate) use agentdesk::server::routes::provider_auth_profiles::*;
            pub(crate) use std::collections::HashMap;
            pub(crate) use crate::domain::provider_auth_profile::ProfileBinding;
            pub(crate) use crate::services::provider::ProviderKind;
            pub(crate) use serde_json::Value;
            pub(crate) use serde_json::json;
            pub(crate) use crate::services::provider_auth_profile::login_tmux_session_name;
            pub(crate) use crate::services::provider_auth_profile::overlay_for_home;
            pub(crate) use crate::services::provider_auth_profile;
            pub(crate) use crate::services::provider_auth_profile::vendor_login_argv;
            agentdesk::__adk_upper_server_routes_provider_auth_profiles_tests!();
            #[cfg(all(test, unix))]
            #[path = "../../src/server/routes/provider_auth_profiles_identity_tests.rs"]
            mod identity_tests;
        }
        #[path = ""]
        pub(crate) mod queue_api {
            pub(crate) use agentdesk::server::routes::queue_api::*;
            pub(crate) use axum::body::Bytes;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use serde_json::json;
            agentdesk::__adk_upper_server_routes_queue_api_cancel_force_tests!();
            agentdesk::__adk_upper_server_routes_queue_api_cancel_queue_preserve_pg_tests!();
            #[cfg(test)]
            #[path = "../../src/server/routes/queue_api_forwarding_tests.rs"]
            pub(crate) mod forwarding_tests;
        }
        #[path = ""]
        pub(crate) mod receipt {
            pub(crate) use agentdesk::server::routes::receipt::*;
            pub(crate) use std::sync::Arc;
            pub(crate) use std::time::Instant;
            pub(crate) use std::sync::atomic::Ordering;
            pub(crate) use axum::response::Response;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use std::time::Duration as StdDuration;
            pub(crate) use crate::receipt;
            #[path = ""]
            pub(crate) mod single_flight {
                pub(crate) use agentdesk::server::routes::receipt::single_flight::*;
                pub(crate) use std::sync::Arc;
                agentdesk::__adk_upper_server_routes_receipt_single_flight_tests!();
            }
            agentdesk::__adk_upper_server_routes_receipt_tests!();
        }
        #[path = ""]
        pub(crate) mod review_verdict {
            pub(crate) use agentdesk::server::routes::review_verdict::*;
            pub(crate) use crate::server::routes::review_verdict::verdict_route::is_valid_commit_sha;
            #[path = ""]
            pub(crate) mod verdict_route {
                pub(crate) use agentdesk::server::routes::review_verdict::verdict_route::*;
                pub(crate) use crate::runtime_layout::is_valid_commit_sha;
                agentdesk::__adk_upper_server_routes_review_verdict_verdict_route_commit_validation_tests!();
            }
        }
        #[path = ""]
        pub(crate) mod reviews {
            pub(crate) use agentdesk::server::routes::reviews::*;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use crate::server::routes::review_verdict::is_valid_commit_sha;
            agentdesk::__adk_upper_server_routes_reviews_recovery_commit_validation_tests!();
            agentdesk::__adk_upper_server_routes_reviews_decision_retention_pg_tests!();
        }
        #[path = ""]
        pub(crate) mod routines {
            pub(crate) use agentdesk::server::routes::routines::*;
            pub(crate) use crate::services::routines::execution_mode::StoredExecutionDefinition;
            pub(crate) use serde_json::Value;
            pub(crate) use crate::server::routes::routines::handlers::attach_routine;
            pub(crate) use crate::server::routes::routines::handlers::kill_routine_session;
            pub(crate) use crate::server::routes::routines::handlers::patch_routine;
            pub(crate) use crate::server::routes::routines::handlers::reset_routine_session;
            #[path = ""]
            pub(crate) mod audit {
                pub(crate) use agentdesk::server::routes::routines::audit::*;
                pub(crate) use crate::services::routines::DeleteRoutineResult;
                agentdesk::__adk_upper_server_routes_routines_audit_tests!();
            }
            #[cfg(test)]
            #[path = "../../src/server/routes/routines/execution_mode_http_tests.rs"]
            mod execution_mode_http_tests;
            #[path = ""]
            pub(crate) mod handlers {
                pub(crate) use agentdesk::server::routes::routines::handlers::*;
                pub(crate) use crate::services::routines::store::RoutineRecord;
                pub(crate) use serde_json::Value;
                pub(crate) use serde_json::json;
                agentdesk::__adk_upper_server_routes_routines_handlers_list_item_tests!();
            }
            #[path = ""]
            pub(crate) mod helpers {
                pub(crate) use agentdesk::server::routes::routines::helpers::*;
                pub(crate) use crate::error::ErrorCode;
                pub(crate) use axum::http::StatusCode;
                agentdesk::__adk_upper_server_routes_routines_helpers_tests!();
            }
            #[path = ""]
            pub(crate) mod responses {
                pub(crate) use agentdesk::server::routes::routines::responses::*;
                pub(crate) use crate::services::routines::DeleteRoutineResult;
                pub(crate) use crate::error::ErrorCode;
                pub(crate) use axum::http::StatusCode;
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
        pub(crate) mod scheduled_messages {
            pub(crate) use agentdesk::server::routes::scheduled_messages::*;
            pub(crate) use crate::server::routes::scheduled_messages::image_input::CreateScheduledMessageBody;
            pub(crate) use chrono::Duration;
            pub(crate) use serde_json::Value as JsonValue;
            pub(crate) use crate::db::scheduled_messages::NewScheduledMessage;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use chrono::Utc;
            pub(crate) use crate::db::scheduled_messages as db;
            pub(crate) use serde_json::json;
            pub(crate) use crate::server::routes::scheduled_messages::create::validate_create;
            #[path = ""]
            pub(crate) mod discord_mentions {
                pub(crate) use agentdesk::server::routes::scheduled_messages::discord_mentions::*;
                pub(crate) use crate::db::scheduled_messages as db;
                agentdesk::__adk_upper_server_routes_scheduled_messages_discord_mentions_tests!();
            }
            #[path = ""]
            pub(crate) mod image_input {
                pub(crate) use agentdesk::server::routes::scheduled_messages::image_input::*;
                pub(crate) use serde_json::Value as JsonValue;
                pub(crate) use base64::engine::general_purpose::STANDARD;
                pub(crate) use crate::server::routes::scheduled_messages::StatusCode;
                pub(crate) use base64::Engine as _;
                pub(crate) use crate::services::discord::outbound::image_format;
                #[cfg(test)]
                #[path = "../../src/server/routes/scheduled_messages/image_activation_tests.rs"]
                mod tests;
                #[cfg(test)]
                #[path = "../../src/server/routes/scheduled_messages/image_json_error_tests.rs"]
                mod json_error_tests;
            }
            #[path = ""]
            pub(crate) mod provider_targets {
                pub(crate) use agentdesk::server::routes::scheduled_messages::provider_targets::*;
                pub(crate) use crate::services::scheduled_messages::provider_targets::ScheduledProviderTargetsBody;
                agentdesk::__adk_upper_server_routes_scheduled_messages_provider_targets_tests!();
            }
            #[cfg(test)]
            #[path = "../../src/server/routes/scheduled_messages/postgres_tests.rs"]
            mod postgres_tests;
            agentdesk::__adk_upper_server_routes_scheduled_messages_tests!();
        }
        #[path = ""]
        pub(crate) mod server_campaigns {
            pub(crate) use agentdesk::server::routes::server_campaigns::*;
            pub(crate) use crate::server::routes::AppState;
            pub(crate) use crate::domain::campaign::model::CampaignState;
            pub(crate) use crate::domain::campaign::model::Command;
            pub(crate) use crate::domain::campaign::model::CommandEnvelope;
            pub(crate) use axum::Json;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use chrono::Utc;
            pub(crate) use serde_json::Value;
            pub(crate) use protocol::body;
            pub(crate) use crate::services::campaign_execution::commands;
            pub(crate) use protocol::id;
            pub(crate) use serde_json::json;
            pub(crate) use crate::db::server_campaigns as store;
            pub(crate) use crate::services::campaign_execution::view;
            #[cfg(test)]
            #[path = "../../src/server/routes/server_campaigns/http_tests.rs"]
            mod http_tests;
            #[cfg(test)]
            #[path = "../../src/server/routes/server_campaigns/decision_tests.rs"]
            mod decision_tests;
        }
        #[path = ""]
        pub(crate) mod session_evidence {
            pub(crate) use agentdesk::server::routes::session_evidence::*;
            pub(crate) use crate::server::routes::AppState;
            pub(crate) use axum::extract::Path;
            pub(crate) use axum::extract::State;
            #[cfg(all(test, unix))]
            #[path = "../../src/server/routes/session_evidence_tests.rs"]
            mod tests;
        }
        #[path = ""]
        pub(crate) mod skills_manifest_audit {
            pub(crate) use agentdesk::server::routes::skills_manifest_audit::*;
            pub(crate) use std::collections::BTreeSet;
            pub(crate) use std::path::PathBuf;
            pub(crate) use serde_json::json;
            pub(crate) use crate::server::routes::skills_api::skill_roots;
            #[cfg(test)]
            #[path = "../../src/server/routes/skills_manifest_audit_tests.rs"]
            mod tests;
        }
        #[path = ""]
        pub(crate) mod stats {
            pub(crate) use agentdesk::server::routes::stats::*;
            pub(crate) use crate::server::routes::AppState;
            pub(crate) use sqlx::PgPool;
            agentdesk::__adk_upper_server_routes_stats_memento_feedback_stats_pg_tests!();
        }
        #[path = ""]
        pub(crate) mod transcript_rotation {
            pub(crate) use agentdesk::server::routes::transcript_rotation::*;
            pub(crate) use crate::server::routes::AppState;
            pub(crate) use poise::serenity_prelude::ChannelId;
            pub(crate) use crate::services::turn_orchestrator::queued_head::v2::rotation::Handoff;
            pub(crate) use crate::domain::provider::ProviderKind;
            pub(crate) use crate::services::turn_orchestrator::QueuePersistenceContext;
            pub(crate) use axum::extract::Request;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use axum::http::header;
            pub(crate) use serde_json::json;
            #[cfg(test)]
            #[path = "../../src/server/routes/transcript_rotation/rotation_tests.rs"]
            mod rotation_tests;
        }
        #[path = ""]
        pub(crate) mod herdr_terminate {
            pub(crate) use agentdesk::server::routes::herdr_terminate::*;
            pub(crate) use crate::services::discord::herdr_terminate::OperatorTerminate;
            pub(crate) use std::net::SocketAddr;
            pub(crate) use axum::http::StatusCode;
            pub(crate) use serde_json::Value;
            pub(crate) use serde_json::json;
            pub(crate) use crate::services::discord::herdr_terminate::terminate_registered_herdr;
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
    pub(crate) mod startup_preflight {
        pub(crate) use agentdesk::server::startup_preflight::*;
        agentdesk::__adk_upper_server_startup_preflight_tests!();
    }
    #[path = ""]
    pub(crate) mod task_dispatch_claims {
        pub(crate) use agentdesk::server::task_dispatch_claims::*;
        pub(crate) use crate::config::ClusterConfig;
        pub(crate) use crate::config::ClusterSemaphoreConfig;
        pub(crate) use chrono::DateTime;
        pub(crate) use sqlx::PgPool;
        pub(crate) use chrono::Utc;
        pub(crate) use serde_json::Value;
        pub(crate) use crate::server::task_dispatch_claims::config_read::claim_task_dispatches;
        pub(crate) use serde_json::json;
        #[path = ""]
        pub(crate) mod config_read {
            pub(crate) use agentdesk::server::task_dispatch_claims::config_read::*;
            pub(crate) use sqlx::PgPool;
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
    pub(crate) mod test_phase_runs {
        pub(crate) use agentdesk::server::test_phase_runs::*;
        agentdesk::__adk_upper_server_test_phase_runs_tests!();
    }
    #[path = ""]
    pub(crate) mod web_surface {
        pub(crate) use agentdesk::server::web_surface::*;
        pub(crate) use std::path::Path;
        pub(crate) use axum::Router;
        pub(crate) use axum::http::header;
        #[path = ""]
        pub(crate) mod host_allowlist {
            pub(crate) use agentdesk::server::web_surface::host_allowlist::*;
            pub(crate) use std::sync::Arc;
            pub(crate) use crate::config::Config;
            pub(crate) use std::time::Duration;
            pub(crate) use std::time::Instant;
            agentdesk::__adk_upper_server_web_surface_host_allowlist_tests!();
        }
        #[cfg(test)]
        #[path = "../../src/server/web_surface/tests.rs"]
        mod tests;
    }
    #[path = ""]
    pub(crate) mod worker_recovery {
        pub(crate) use agentdesk::server::worker_recovery::*;
        pub(crate) use std::sync::Arc;
        pub(crate) use std::sync::atomic::AtomicBool;
        pub(crate) use std::sync::atomic::AtomicUsize;
        pub(crate) use std::time::Duration;
        pub(crate) use tokio::time::Instant;
        pub(crate) use std::sync::atomic::Ordering;
        pub(crate) use crate::server::worker_registry::WorkerRestartBudget;
        pub(crate) use crate::server::worker_registry::WorkerRestartPolicy;
        pub(crate) use crate::server::worker_registry::WorkerSpec;
        agentdesk::__adk_upper_server_worker_recovery_tests!();
        agentdesk::__adk_upper_server_worker_recovery_windows_contract!();
    }
    #[path = ""]
    pub(crate) mod worker_registry {
        pub(crate) use agentdesk::server::worker_registry::*;
        pub(crate) use std::sync::Arc;
        pub(crate) use std::sync::atomic::AtomicBool;
        pub(crate) use crate::services::cluster::node_registry::ClusterRuntime;
        pub(crate) use crate::config::Config;
        pub(crate) use std::time::Duration;
        pub(crate) use crate::services::discord::health::HealthRegistry;
        pub(crate) use std::sync::atomic::Ordering;
        pub(crate) use sqlx::PgPool;
        pub(crate) use crate::engine::PolicyEngine;
        #[path = ""]
        pub(crate) mod registry {
            pub(crate) use agentdesk::server::worker_registry::registry::*;
            #[cfg(all(test, unix))]
            #[path = "../../src/server/worker_registry/outbox_slot_reset_pg_tests.rs"]
            mod outbox_slot_reset_pg_tests;
        }
        agentdesk::__adk_upper_server_worker_registry_leader_takeover_tests!();
    }
    #[path = ""]
    pub(crate) mod ws {
        pub(crate) use agentdesk::server::ws::*;
        agentdesk::__adk_upper_server_ws_ws_auth_gate_tests!();
    }
    agentdesk::__adk_upper_server_policy_tick_schedule_tests!();
    agentdesk::__adk_upper_server_rate_limit_header_tests!();
    agentdesk::__adk_upper_server_claude_oauth_usage_tests!();
    agentdesk::__adk_upper_server_message_outbox_retry_tests!();
    agentdesk::__adk_upper_server_control_plane_auth_tests!();
}
