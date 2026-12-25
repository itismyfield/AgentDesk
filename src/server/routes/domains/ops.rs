use axum::{
    Router,
    routing::{delete, get, patch, post},
};

use super::super::{
    ApiRouter, AppState, docs, e2e_continuous, e2e_control, health_api, prompt_manifest_retention,
    protected_api_domain, public_api_domain, routines, skills_api,
};

pub(crate) fn router(state: AppState) -> ApiRouter {
    let router = protected_api_domain(
        Router::new()
            .route("/discord/card", post(health_api::card_handler))
            .route("/discord/send", post(health_api::send_handler))
            // Destructive E2E routes are conditionally mounted in the enabled branch below.
            .route(
                "/discord/send-to-agent",
                post(health_api::send_to_agent_handler),
            )
            .route("/skills/catalog", get(skills_api::catalog))
            .route("/skills/ranking", get(skills_api::ranking))
            .route(
                "/prompt-manifest/retention",
                get(prompt_manifest_retention::get_retention_status),
            )
            .route("/e2e/continuous/latest", get(e2e_continuous::latest))
            .route(
                "/routines",
                get(routines::list_routines).post(routines::attach_routine),
            )
            .route("/routines/runs/{run}/receipt", get(routines::watch_receipt))
            .route("/routines/metrics", get(routines::routine_metrics))
            .route("/routines/runs/archive", get(routines::routine_run_archive))
            .route(
                "/routines/runs/search",
                get(routines::search_routine_run_results),
            )
            .route("/routines/{id}", patch(routines::patch_routine))
            .route("/routines/{id}/runs", get(routines::list_routine_runs))
            .route("/routines/{id}/pause", post(routines::pause_routine))
            .route("/routines/{id}/resume", post(routines::resume_routine))
            .route("/routines/{id}/detach", post(routines::detach_routine))
            .route("/routines/{id}/run-now", post(routines::run_routine_now))
            .route("/docs", get(docs::api_docs))
            .route("/docs/{segment}", get(docs::api_docs_group_or_category))
            .route(
                "/docs/{group}/{category}",
                get(docs::api_docs_group_category),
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
