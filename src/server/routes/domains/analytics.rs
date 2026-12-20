use axum::{
    Router,
    extract::DefaultBodyLimit,
    routing::{get, post},
};

use super::super::{
    ApiRouter, AppState, analytics, local_quotas, protected_api_domain, receipt, telemetry_latency,
};

// Category: analytics

pub(crate) fn router(state: AppState) -> ApiRouter {
    let local = Router::new().route("/quotas/local", get(local_quotas::get_local_quotas));
    if !state.config.cluster.runtime_profile.modules().admin_api {
        return protected_api_domain(local, state);
    }
    protected_api_domain(
        local
            .route("/quotas/overview", get(local_quotas::overview::get))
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
            ),
        state,
    )
}
