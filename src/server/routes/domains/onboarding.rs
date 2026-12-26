use axum::{
    Router,
    routing::{get, post},
};

use super::super::{ApiRouter, AppState, onboarding, protected_api_domain};

pub(crate) fn router(state: AppState) -> ApiRouter {
    protected_api_domain(
        Router::new()
            .route("/onboarding/status", get(onboarding::status))
            .route(
                "/cluster/join-instructions",
                get(onboarding::join_instructions),
            )
            .route(
                "/onboarding/draft",
                get(onboarding::draft_get)
                    .put(onboarding::draft_put)
                    .delete(onboarding::draft_delete),
            )
            .route(
                "/onboarding/validate-token",
                post(onboarding::validate_token),
            )
            .route("/onboarding/channels", post(onboarding::channels_post))
            .route("/onboarding/complete", post(onboarding::complete))
            .route(
                "/onboarding/check-provider",
                post(onboarding::check_provider),
            )
            .route("/onboarding/engines", get(onboarding::engines))
            .route(
                "/onboarding/install-engine",
                post(onboarding::install_engine),
            )
            .route(
                "/onboarding/memory",
                get(onboarding::memory_get).post(onboarding::memory_post),
            )
            .route(
                "/onboarding/generate-prompt",
                post(onboarding::generate_prompt),
            ),
        state,
    )
}
