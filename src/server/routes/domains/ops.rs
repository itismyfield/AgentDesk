use axum::{
    Router,
    routing::{delete, get, patch, post},
};

use super::super::{
    ApiRouter, AppState, cluster, cron_api, dispatched_sessions, docs, e2e_control, health_api,
    maintenance, message_outbox, messages, prompt_manifest_retention, protected_api_domain,
    provider_cli_api, public_api_domain, routines, skills_api,
};

pub(crate) fn router(state: AppState) -> ApiRouter {
    let router = protected_api_domain(
        Router::new()
            .route("/message-outbox/failed", get(message_outbox::list_failed))
            .route(
                "/message-outbox/failed/redrive",
                post(message_outbox::redrive_failed),
            )
            .route("/discord/send", post(health_api::send_handler))
            .route(
                "/discord/bot-tokens/reload",
                post(health_api::reload_discord_bot_tokens_handler),
            )
            // Destructive E2E routes are conditionally mounted in the enabled branch below.
            .route(
                "/discord/send-to-agent",
                post(health_api::send_to_agent_handler),
            )
            .route("/discord/send-dm", post(health_api::senddm_handler))
            .route("/cluster/resource-locks", get(cluster::list_resource_locks))
            .route(
                "/cluster/resource-locks/acquire",
                post(cluster::acquire_resource_lock),
            )
            .route(
                "/cluster/resource-locks/heartbeat",
                post(cluster::heartbeat_resource_lock),
            )
            .route(
                "/cluster/resource-locks/release",
                post(cluster::release_resource_lock),
            )
            .route(
                "/cluster/resource-locks/reclaim-expired",
                post(cluster::reclaim_expired_resource_locks),
            )
            .route(
                "/cluster/test-phase-runs",
                get(cluster::list_test_phase_runs),
            )
            .route(
                "/cluster/test-phase-runs/upsert",
                post(cluster::upsert_test_phase_run),
            )
            .route(
                "/cluster/test-phase-runs/start",
                post(cluster::start_test_phase_run),
            )
            .route(
                "/cluster/test-phase-runs/complete",
                post(cluster::complete_test_phase_run),
            )
            .route(
                "/cluster/test-phase-runs/evidence",
                get(cluster::latest_test_phase_evidence),
            )
            .route(
                "/cluster/task-dispatches/claim",
                post(cluster::claim_task_dispatches),
            )
            .route("/cluster/issue-specs", get(cluster::list_issue_specs))
            .route(
                "/cluster/issue-specs/upsert",
                post(cluster::upsert_issue_spec),
            )
            .route(
                "/dispatched-sessions/cleanup",
                delete(dispatched_sessions::cleanup_sessions),
            )
            .route(
                "/dispatched-sessions/gc-threads",
                delete(dispatched_sessions::gc_thread_sessions),
            )
            // #1067: watch-agent-turn skill promotion — capture the last N lines
            // of the tmux pane bound to a session id.
            .route(
                "/messages",
                get(messages::list_messages).post(messages::create_message),
            )
            .route("/skills/catalog", get(skills_api::catalog))
            .route("/skills/ranking", get(skills_api::ranking))
            .route("/skills/prune", post(skills_api::prune))
            .route("/cron-jobs", get(cron_api::list_cron_jobs))
            .route("/maintenance/jobs", get(maintenance::list_jobs))
            .route(
                "/prompt-manifest/retention",
                get(prompt_manifest_retention::get_retention_status),
            )
            .route(
                "/routines",
                get(routines::list_routines).post(routines::attach_routine),
            )
            .route("/routines/metrics", get(routines::routine_metrics))
            .route("/routines/runs/archive", get(routines::routine_run_archive))
            .route(
                "/routines/runs/search",
                get(routines::search_routine_run_results),
            )
            .route(
                "/routines/{id}",
                get(routines::get_routine)
                    .patch(routines::patch_routine)
                    .delete(routines::delete_routine),
            )
            .route("/routines/{id}/runs", get(routines::list_routine_runs))
            .route("/routines/{id}/pause", post(routines::pause_routine))
            .route("/routines/{id}/resume", post(routines::resume_routine))
            .route("/routines/{id}/detach", post(routines::detach_routine))
            .route("/routines/{id}/run-now", post(routines::run_routine_now))
            .route(
                "/routines/{id}/session/reset",
                post(routines::reset_routine_session),
            )
            .route(
                "/routines/{id}/session/kill",
                post(routines::kill_routine_session),
            )
            .route("/help", get(docs::api_help))
            .route("/docs", get(docs::api_docs))
            .route("/docs/{segment}", get(docs::api_docs_group_or_category))
            .route(
                "/docs/{group}/{category}",
                get(docs::api_docs_group_category),
            )
            .route(
                "/provider-cli/{provider}",
                patch(provider_cli_api::patch_provider_cli),
            ),
        state.clone(),
    );
    let router = router.merge(public_api_domain(Router::new().route(
        "/routines/{id}/hook/{token}",
        post(routines::routine_hook).layer(axum::extract::DefaultBodyLimit::max(64 * 1024)),
    )));
    // Keep this branch below the ordinary route chain so disabled boots expose no
    // method router or body extractor for any /e2e/discord path.
    if crate::services::discord::e2e_control::enabled() {
        crate::services::discord::e2e_control::sweep_expired();
        router.merge(protected_api_domain(
            Router::new()
                .route(
                    "/e2e/discord/channels/{channel_id}/messages/{message_id}",
                    delete(e2e_control::delete_discord_message),
                )
                .route(
                    "/e2e/discord/failures",
                    post(e2e_control::inject_discord_failure)
                        .delete(e2e_control::clear_discord_failure),
                ),
            state,
        ))
    } else {
        router
    }
}
