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
use agentdesk::services;
#[cfg(test)]
use agentdesk::ke_assembly_test_host;
#[cfg(test)]
use agentdesk::ke_engine_test_host;
#[cfg(test)]
use agentdesk::krx_session_host_tests;

#[cfg(test)]
#[path = ""]
mod server {
    use agentdesk::server::*;
    #[path = ""]
    mod dashboard_auth {
        use agentdesk::server::dashboard_auth::*;
        #[cfg(test)]
        #[path = "../../src/server/dashboard_auth/tests.rs"]
        mod tests;
    }
    #[path = ""]
    mod dashboard_provision {
        use agentdesk::server::dashboard_provision::*;
        agentdesk::__adk_upper_server_dashboard_provision_tests!($);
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
            agentdesk::__adk_upper_server_dto_agents_tests!($);
        }
        #[path = ""]
        mod dispatches {
            use agentdesk::server::dto::dispatches::*;
            agentdesk::__adk_upper_server_dto_dispatches_tests!($);
        }
    }
    #[path = ""]
    mod issue_specs {
        use agentdesk::server::issue_specs::*;
        agentdesk::__adk_upper_server_issue_specs_tests!($);
        agentdesk::__adk_upper_server_issue_specs_issue_specs_pg_tests!($);
    }
    #[path = ""]
    mod maintenance {
        use agentdesk::server::maintenance::*;
        #[path = ""]
        mod storage_jobs {
            use agentdesk::server::maintenance::storage_jobs::*;
            agentdesk::__adk_upper_server_maintenance_storage_jobs_tests!($);
        }
        agentdesk::__adk_upper_server_maintenance_registry_membership_tests!($);
    }
    #[path = ""]
    mod multinode_regression {
        use agentdesk::server::multinode_regression::*;
        agentdesk::__adk_upper_server_multinode_regression_multinode_regression_pg_tests!($);
    }
    #[path = ""]
    mod outbox_actionable_delivery {
        use agentdesk::server::outbox_actionable_delivery::*;
        #[path = ""]
        mod routine_incident {
            use agentdesk::server::outbox_actionable_delivery::routine_incident::*;
            agentdesk::__adk_upper_server_outbox_actionable_delivery_routine_incident_tests!($);
        }
        #[cfg(test)]
        #[path = "../../src/server/outbox_actionable_delivery/routine_incident_pg_tests.rs"]
        mod routine_incident_pg_tests;
        agentdesk::__adk_upper_server_outbox_actionable_delivery_tests!($);
    }
    #[path = ""]
    mod outbox_delivery_alert {
        use agentdesk::server::outbox_delivery_alert::*;
        agentdesk::__adk_upper_server_outbox_delivery_alert_tests!($);
    }
    #[path = ""]
    mod outbox_worker {
        use agentdesk::server::outbox_worker::*;
        #[cfg(test)]
        #[path = "../../src/server/outbox_worker/attachment_pg_tests.rs"]
        mod attachment_pg_tests;
        #[cfg(test)]
        #[path = "../../src/server/outbox_worker/session_notice_pg_tests.rs"]
        mod session_notice_pg_tests;
        agentdesk::__adk_upper_server_outbox_worker_origin_fixture!($);
        #[cfg(test)]
        #[path = "../../src/server/outbox_worker/guard_retry_pg_tests.rs"]
        mod guard_retry_pg_tests;
    }
    #[path = ""]
    mod policy_tick_logging {
        use agentdesk::server::policy_tick_logging::*;
        agentdesk::__adk_upper_server_policy_tick_logging_tests!($);
    }
    #[path = ""]
    mod rate_limit_sync {
        use agentdesk::server::rate_limit_sync::*;
        #[path = ""]
        mod backoff {
            use agentdesk::server::rate_limit_sync::backoff::*;
            agentdesk::__adk_upper_server_rate_limit_sync_backoff_tests!($);
        }
        agentdesk::__adk_upper_server_rate_limit_sync_tests!($);
    }
    #[path = ""]
    mod resource_locks {
        use agentdesk::server::resource_locks::*;
        agentdesk::__adk_upper_server_resource_locks_resource_locks_pg_tests!($);
    }
    #[path = ""]
    mod routes {
        use agentdesk::server::routes::*;
        #[cfg(test)]
        #[path = "../../src/server/routes/agent_input_tests.rs"]
        mod agent_input_tests;
        #[path = ""]
        mod agents {
            use agentdesk::server::routes::agents::*;
            agentdesk::__adk_upper_server_routes_agents_tmux_relay_adoption_state_tests!($);
            #[cfg(all(test, unix))]
            #[path = "../../src/server/routes/agents_host_guard_tests.rs"]
            mod host_guard_tests;
        }
        #[path = ""]
        mod agents_crud {
            use agentdesk::server::routes::agents_crud::*;
            agentdesk::__adk_upper_server_routes_agents_crud_restart_gate_tests!($);
            agentdesk::__adk_upper_server_routes_agents_crud_config_secret_tests!($);
            agentdesk::__adk_upper_server_routes_agents_crud_prompt_auto_commit_tests!($);
        }
        #[path = ""]
        mod agents_input_result {
            use agentdesk::server::routes::agents_input_result::*;
            #[cfg(test)]
            #[path = "../../src/server/routes/agents_input_result_tests.rs"]
            mod tests;
        }
        #[path = ""]
        mod agents_setup {
            use agentdesk::server::routes::agents_setup::*;
            #[cfg(test)]
            #[path = "../../src/server/routes/agents_setup_validation_tests.rs"]
            mod validation_tests;
            agentdesk::__adk_upper_server_routes_agents_setup_config_secret_tests!($);
        }
        #[path = ""]
        mod agents_turn_deliver {
            use agentdesk::server::routes::agents_turn_deliver::*;
            agentdesk::__adk_upper_server_routes_agents_turn_deliver_tests!($);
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
            agentdesk::__adk_upper_server_routes_agents_turn_target_tests!($);
        }
        #[cfg(test)]
        #[path = "../../src/server/routes/api_transport_tests.rs"]
        mod api_transport_tests;
        #[path = ""]
        mod auth {
            use agentdesk::server::routes::auth::*;
            #[path = ""]
            mod tailnet_peer {
                use agentdesk::server::routes::auth::tailnet_peer::*;
                #[cfg(test)]
                #[path = "../../src/server/routes/auth/tailnet_peer_tests.rs"]
                mod tests;
            }
            agentdesk::__adk_upper_server_routes_auth_tests!($);
        }
        #[path = ""]
        mod campaigns {
            use agentdesk::server::routes::campaigns::*;
            agentdesk::__adk_upper_server_routes_campaigns_tests!($, "../../src/server/routes/campaigns/tests/patch_tests.rs");
        }
        #[path = ""]
        mod cluster {
            use agentdesk::server::routes::cluster::*;
            agentdesk::__adk_upper_server_routes_cluster_idle_kill_config_tests!($);
        }
        #[cfg(test)]
        #[path = "../../src/server/routes/decisions_tests.rs"]
        mod decisions_tests;
        #[path = ""]
        mod departments {
            use agentdesk::server::routes::departments::*;
            agentdesk::__adk_upper_server_routes_departments_tests!($);
        }
        #[path = ""]
        mod discord {
            use agentdesk::server::routes::discord::*;
            agentdesk::__adk_upper_server_routes_discord_tests!($);
        }
        #[path = ""]
        mod dispatched_sessions {
            use agentdesk::server::routes::dispatched_sessions::*;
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
                agentdesk::__adk_upper_server_routes_dispatches_crud_status_conflict_tests!($);
                agentdesk::__adk_upper_server_routes_dispatches_crud_tests!($);
            }
        }
        #[path = ""]
        mod docs {
            use agentdesk::server::routes::docs::*;
            #[path = ""]
            mod group_response {
                use agentdesk::server::routes::docs::group_response::*;
                agentdesk::__adk_upper_server_routes_docs_group_response_tests!($);
            }
            #[path = ""]
            mod inventory {
                use agentdesk::server::routes::docs::inventory::*;
                #[cfg(test)]
                #[path = "../../src/server/routes/docs/inventory/endpoints_tests.rs"]
                mod endpoints;
            }
            #[cfg(test)]
            #[path = "../../src/server/routes/docs/snapshot_tests.rs"]
            mod snapshot_tests;
            agentdesk::__adk_upper_server_routes_docs_tests!($);
        }
        #[path = ""]
        mod e2e_control {
            use agentdesk::server::routes::e2e_control::*;
            agentdesk::__adk_upper_server_routes_e2e_control_tests!($);
        }
        #[path = ""]
        mod escalation {
            use agentdesk::server::routes::escalation::*;
            agentdesk::__adk_upper_server_routes_escalation_manual_decision_gate_tests!($);
            agentdesk::__adk_upper_server_routes_escalation_retired_settings_route_tests!($);
        }
        #[path = ""]
        mod etag {
            use agentdesk::server::routes::etag::*;
            agentdesk::__adk_upper_server_routes_etag_tests!($);
        }
        #[path = ""]
        mod github {
            use agentdesk::server::routes::github::*;
            #[path = ""]
            mod issue_duplicate {
                use agentdesk::server::routes::github::issue_duplicate::*;
                #[cfg(test)]
                #[path = "../../src/server/routes/github/issue_duplicate_tests.rs"]
                mod tests;
            }
            agentdesk::__adk_upper_server_routes_github_tests!($);
        }
        #[path = ""]
        mod health_api {
            use agentdesk::server::routes::health_api::*;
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
                    #[cfg(all(test, unix))]
                    #[path = "../../src/server/routes/health_api/runtime_profile/managed_herdr_tests.rs"]
                    mod tests;
                }
                agentdesk::__adk_upper_server_routes_health_api_runtime_profile_tests!($);
            }
            #[path = ""]
            mod session_repair {
                use agentdesk::server::routes::health_api::session_repair::*;
                agentdesk::__adk_upper_server_routes_health_api_session_repair_tests!($);
            }
            #[cfg(all(test, unix))]
            #[path = "../../src/server/routes/health_api/unread_tail_attribution_tests.rs"]
            mod unread_tail_attribution_tests;
            #[path = ""]
            mod writer_readiness {
                use agentdesk::server::routes::health_api::writer_readiness::*;
                agentdesk::__adk_upper_server_routes_health_api_writer_readiness_tests!($);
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
            agentdesk::__adk_upper_server_routes_kakao_calendar_tests!($);
        }
        #[path = ""]
        mod kanban {
            use agentdesk::server::routes::kanban::*;
            agentdesk::__adk_upper_server_routes_kanban_update_card_validation_tests!($);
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
            agentdesk::__adk_upper_server_routes_memory_api_request_body_tests!($);
        }
        #[path = ""]
        mod message_outbox {
            use agentdesk::server::routes::message_outbox::*;
            agentdesk::__adk_upper_server_routes_message_outbox_tests!($);
        }
        #[path = ""]
        mod pipeline {
            use agentdesk::server::routes::pipeline::*;
            #[cfg(test)]
            #[path = "../../src/server/routes/pipeline_stage_save_tests.rs"]
            mod stage_save_tests;
        }
        #[path = ""]
        mod pr_summary {
            use agentdesk::server::routes::pr_summary::*;
            agentdesk::__adk_upper_server_routes_pr_summary_tests!($);
        }
        #[path = ""]
        mod prompt_audit {
            use agentdesk::server::routes::prompt_audit::*;
            #[cfg(test)]
            #[path = "../../src/server/routes/prompt_audit/tests.rs"]
            mod tests;
        }
        #[path = ""]
        mod provider_auth_profiles {
            use agentdesk::server::routes::provider_auth_profiles::*;
            agentdesk::__adk_upper_server_routes_provider_auth_profiles_tests!($);
            #[cfg(all(test, unix))]
            #[path = "../../src/server/routes/provider_auth_profiles_identity_tests.rs"]
            mod identity_tests;
        }
        #[path = ""]
        mod queue_api {
            use agentdesk::server::routes::queue_api::*;
            agentdesk::__adk_upper_server_routes_queue_api_cancel_force_tests!($);
            agentdesk::__adk_upper_server_routes_queue_api_cancel_queue_preserve_pg_tests!($);
            #[cfg(test)]
            #[path = "../../src/server/routes/queue_api_forwarding_tests.rs"]
            pub(crate) mod forwarding_tests;
        }
        #[path = ""]
        mod receipt {
            use agentdesk::server::routes::receipt::*;
            #[path = ""]
            mod single_flight {
                use agentdesk::server::routes::receipt::single_flight::*;
                agentdesk::__adk_upper_server_routes_receipt_single_flight_tests!($);
            }
            agentdesk::__adk_upper_server_routes_receipt_tests!($);
        }
        #[path = ""]
        mod review_verdict {
            use agentdesk::server::routes::review_verdict::*;
            #[path = ""]
            mod verdict_route {
                use agentdesk::server::routes::review_verdict::verdict_route::*;
                agentdesk::__adk_upper_server_routes_review_verdict_verdict_route_commit_validation_tests!($);
            }
        }
        #[path = ""]
        mod reviews {
            use agentdesk::server::routes::reviews::*;
            agentdesk::__adk_upper_server_routes_reviews_recovery_commit_validation_tests!($);
            agentdesk::__adk_upper_server_routes_reviews_decision_retention_pg_tests!($);
        }
        #[path = ""]
        mod routines {
            use agentdesk::server::routes::routines::*;
            #[path = ""]
            mod audit {
                use agentdesk::server::routes::routines::audit::*;
                agentdesk::__adk_upper_server_routes_routines_audit_tests!($);
            }
            #[cfg(test)]
            #[path = "../../src/server/routes/routines/execution_mode_http_tests.rs"]
            mod execution_mode_http_tests;
            #[path = ""]
            mod handlers {
                use agentdesk::server::routes::routines::handlers::*;
                agentdesk::__adk_upper_server_routes_routines_handlers_list_item_tests!($);
            }
            #[path = ""]
            mod helpers {
                use agentdesk::server::routes::routines::helpers::*;
                agentdesk::__adk_upper_server_routes_routines_helpers_tests!($);
            }
            #[path = ""]
            mod responses {
                use agentdesk::server::routes::routines::responses::*;
                agentdesk::__adk_upper_server_routes_routines_responses_tests!($);
            }
            agentdesk::__adk_upper_server_routes_routines_tests!($);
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
            #[path = ""]
            mod discord_mentions {
                use agentdesk::server::routes::scheduled_messages::discord_mentions::*;
                agentdesk::__adk_upper_server_routes_scheduled_messages_discord_mentions_tests!($);
            }
            #[path = ""]
            mod image_input {
                use agentdesk::server::routes::scheduled_messages::image_input::*;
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
                agentdesk::__adk_upper_server_routes_scheduled_messages_provider_targets_tests!($);
            }
            #[cfg(test)]
            #[path = "../../src/server/routes/scheduled_messages/postgres_tests.rs"]
            mod postgres_tests;
            agentdesk::__adk_upper_server_routes_scheduled_messages_tests!($);
        }
        #[path = ""]
        mod server_campaigns {
            use agentdesk::server::routes::server_campaigns::*;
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
            #[cfg(all(test, unix))]
            #[path = "../../src/server/routes/session_evidence_tests.rs"]
            mod tests;
        }
        #[path = ""]
        mod skills_manifest_audit {
            use agentdesk::server::routes::skills_manifest_audit::*;
            #[cfg(test)]
            #[path = "../../src/server/routes/skills_manifest_audit_tests.rs"]
            mod tests;
        }
        #[path = ""]
        mod stats {
            use agentdesk::server::routes::stats::*;
            agentdesk::__adk_upper_server_routes_stats_memento_feedback_stats_pg_tests!($);
        }
        #[path = ""]
        mod transcript_rotation {
            use agentdesk::server::routes::transcript_rotation::*;
            #[cfg(test)]
            #[path = "../../src/server/routes/transcript_rotation/rotation_tests.rs"]
            mod rotation_tests;
        }
        #[path = ""]
        mod herdr_terminate {
            use agentdesk::server::routes::herdr_terminate::*;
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
        agentdesk::__adk_upper_server_routes_audit_explicit_auth_routes_tests!($);
        agentdesk::__adk_upper_server_routes_bind_security_tests!($);
    }
    #[path = ""]
    mod startup_preflight {
        use agentdesk::server::startup_preflight::*;
        agentdesk::__adk_upper_server_startup_preflight_tests!($);
    }
    #[path = ""]
    mod task_dispatch_claims {
        use agentdesk::server::task_dispatch_claims::*;
        #[path = ""]
        mod config_read {
            use agentdesk::server::task_dispatch_claims::config_read::*;
            #[cfg(all(test, unix))]
            #[path = "../../src/server/task_dispatch_claims/config_read_tests.rs"]
            mod config_read_tests;
        }
        #[cfg(test)]
        #[path = "../../src/server/task_dispatch_claims_replay_tests.rs"]
        mod replay_tests;
        agentdesk::__adk_upper_server_task_dispatch_claims_task_dispatch_claims_pg_tests!($);
    }
    #[path = ""]
    mod test_phase_runs {
        use agentdesk::server::test_phase_runs::*;
        agentdesk::__adk_upper_server_test_phase_runs_tests!($);
    }
    #[path = ""]
    mod web_surface {
        use agentdesk::server::web_surface::*;
        #[path = ""]
        mod host_allowlist {
            use agentdesk::server::web_surface::host_allowlist::*;
            agentdesk::__adk_upper_server_web_surface_host_allowlist_tests!($);
        }
        #[cfg(test)]
        #[path = "../../src/server/web_surface/tests.rs"]
        mod tests;
    }
    #[path = ""]
    mod worker_recovery {
        use agentdesk::server::worker_recovery::*;
        agentdesk::__adk_upper_server_worker_recovery_tests!($);
        agentdesk::__adk_upper_server_worker_recovery_windows_contract!($);
    }
    #[path = ""]
    mod worker_registry {
        use agentdesk::server::worker_registry::*;
        #[path = ""]
        mod registry {
            use agentdesk::server::worker_registry::registry::*;
            #[cfg(all(test, unix))]
            #[path = "../../src/server/worker_registry/outbox_slot_reset_pg_tests.rs"]
            mod outbox_slot_reset_pg_tests;
        }
        agentdesk::__adk_upper_server_worker_registry_leader_takeover_tests!($);
    }
    #[path = ""]
    mod ws {
        use agentdesk::server::ws::*;
        agentdesk::__adk_upper_server_ws_ws_auth_gate_tests!($);
    }
    agentdesk::__adk_upper_server_policy_tick_schedule_tests!($);
    agentdesk::__adk_upper_server_rate_limit_header_tests!($);
    agentdesk::__adk_upper_server_claude_oauth_usage_tests!($);
    agentdesk::__adk_upper_server_message_outbox_retry_tests!($);
    agentdesk::__adk_upper_server_control_plane_auth_tests!($);
}
