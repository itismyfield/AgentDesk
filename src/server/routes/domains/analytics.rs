use axum::{Router, routing::get};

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
            .route("/analytics", get(analytics::analytics))
            .route("/analytics/invariants", get(analytics::invariants))
            .route("/analytics/observability", get(analytics::observability))
            .route("/analytics/policy-hooks", get(analytics::policy_hooks))
            .route("/activity-heatmap", get(analytics::activity_heatmap))
            .route("/receipt", get(receipt::get_receipt))
            .route("/token-analytics", get(receipt::get_token_analytics))
            .route("/audit-logs", get(analytics::audit_logs))
            .route("/machine-status", get(analytics::machine_status))
            .route("/rate-limits", get(analytics::rate_limits))
            .route("/skills-trend", get(analytics::skills_trend))
            .route(
                "/telemetry/latency-range",
                get(telemetry_latency::latency_range),
            ),
        state,
    )
}
