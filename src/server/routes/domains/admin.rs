use axum::{
    Router,
    extract::DefaultBodyLimit,
    middleware::map_response,
    routing::{get, post, put},
};

use super::super::{
    ApiRouter, AppState, campaigns, home_metrics, protected_api_domain, release_notes, search,
    settings, stats,
};

// Category: admin

/// The ledger PUT carries the whole DAG, so only these routes raise the body limit.
fn campaign_router() -> ApiRouter {
    Router::new()
        .route("/campaigns", get(campaigns::list).post(campaigns::create))
        .route(
            "/campaigns/{id}",
            get(campaigns::get)
                .put(campaigns::replace)
                .delete(campaigns::delete),
        )
        .route("/campaigns/{id}/history", get(campaigns::history))
        .route(
            "/campaigns/{id}/nodes/{node_id}",
            get(campaigns::get_node).patch(campaigns::patch_node),
        )
        .layer(DefaultBodyLimit::max(campaigns::LEDGER_BODY_LIMIT_BYTES))
        .layer(map_response(campaigns::body_limit_envelope))
}

/// Release notes carry whole A2UI documents; the PUT answers 413 above the 1 MiB limit.
fn release_notes_router() -> ApiRouter {
    Router::new()
        .route(
            "/release-notes",
            get(release_notes::list).put(release_notes::put),
        )
        .route("/release-notes/{id}", get(release_notes::get))
        .layer(DefaultBodyLimit::max(release_notes::BODY_LIMIT_BYTES))
        .route(
            "/release-notes/assets/{name}",
            put(release_notes::assets::put).layer(DefaultBodyLimit::max(
                release_notes::assets::BODY_LIMIT_BYTES,
            )),
        )
        .route(
            "/release-notes/assets/{name}",
            get(release_notes::assets::get),
        )
}

pub(crate) fn router(state: AppState) -> ApiRouter {
    protected_api_domain(
        Router::new()
            .route("/search", get(search::get))
            .merge(campaign_router())
            .route(
                "/campaigns/{id}/deploy-check/events",
                post(campaigns::deploy_checks::event).layer(DefaultBodyLimit::max(
                    campaigns::deploy_checks::BODY_LIMIT_BYTES,
                )),
            )
            .merge(release_notes_router())
            .route("/stats", get(stats::get_stats))
            .route("/stats/memento", get(stats::get_memento_stats))
            .route(
                "/settings",
                get(settings::get_settings).put(settings::put_settings),
            )
            .route(
                "/settings/config",
                get(settings::get_config_entries).patch(settings::patch_config_entries),
            )
            .route(
                "/settings/runtime-config",
                get(settings::get_runtime_config)
                    .put(settings::put_runtime_config)
                    .patch(settings::patch_runtime_config),
            )
            .route(
                "/settings/operator-connectors",
                get(settings::get_operator_connectors),
            )
            .route("/home/kpi-trends", get(home_metrics::home_kpi_trends)),
        state,
    )
}
