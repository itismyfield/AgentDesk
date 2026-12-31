use axum::{
    Router,
    routing::{get, post},
};

use super::super::{
    ApiRouter, AppState, auth, docs, health_api, protected_api_domain, public_api_domain,
};

pub(crate) fn router(state: AppState) -> ApiRouter {
    public_api_domain(
        Router::new()
            .route("/health", get(health_api::health_handler))
            .route("/auth/session", get(auth::get_session)),
    )
    .merge(protected_api_domain(
        Router::new()
            .route("/auth/ws-ticket", post(auth::issue_ws_ticket))
            .route("/docs", get(docs::api_docs))
            .route("/docs/{segment}", get(docs::api_docs_group_or_category))
            .route(
                "/docs/{group}/{category}",
                get(docs::api_docs_group_category),
            ),
        state,
    ))
}
