use axum::{
    Router,
    routing::{get, post},
};

use super::super::{
    ApiRouter, AppState, auth, health_api, protected_api_domain, public_api_domain,
};

// Category: ops and integrations

macro_rules! __adk_probe_item_12_1 {
    ($__vis0:vis) => {
$__vis0 fn router(state: AppState) -> ApiRouter {
    public_api_domain(
        Router::new()
            .route("/health", get(health_api::health_handler))
            .route("/auth/session", get(auth::get_session)),
    )
    .merge(protected_api_domain(
        Router::new().route("/auth/ws-ticket", post(auth::issue_ws_ticket)),
        state,
    ))
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_12_1!(pub(crate));
#[cfg(feature = "test-support")]
__adk_probe_item_12_1!(pub);
