use axum::{
    Router,
    extract::DefaultBodyLimit,
    routing::{get, post},
};

use super::super::{
    ApiRouter, AppState, analytics, protected_api_domain, receipt, telemetry_latency,
};

// Category: analytics

pub(crate) fn router(state: AppState) -> ApiRouter {
    if !state.config.cluster.runtime_profile.modules().admin_api {
        return Router::new();
    }
    protected_api_domain(
        Router::new()
            .route("/receipt", get(receipt::get_receipt))
            .route("/token-analytics", get(receipt::get_token_analytics))
            .route("/audit-logs", get(analytics::audit_logs))
            .route("/rate-limits", get(analytics::rate_limits))
            .route(
                "/rate-limits/ingest",
                post(analytics::ingest::ingest)
                    .with_state(state.pg_pool.clone())
                    .layer(DefaultBodyLimit::max(4096)),
            )
            .route(
                "/telemetry/latency-range",
                get(telemetry_latency::latency_range),
            )
            .route(
                "/agents/{id}/time-split",
                get(telemetry_latency::time_split),
            )
            .route(
                "/agents/{id}/tool-activity",
                get(telemetry_latency::tool_activity),
            ),
        state,
    )
}
