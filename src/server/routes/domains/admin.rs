use axum::{
    Router,
    extract::DefaultBodyLimit,
    middleware::map_response,
    routing::{get, post, put},
};

use super::super::{
    ApiRouter, AppState, campaigns, escalation, home_metrics, protected_api_domain, release_notes,
    search, server_campaigns, settings, stats,
};

pub(in crate::server::routes) mod human_waits;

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

fn server_campaign_router() -> ApiRouter {
    Router::new()
        .route("/human-waits", get(human_waits::list_human_waits))
        .route(
            "/server-campaigns",
            get(server_campaigns::list).post(server_campaigns::create),
        )
        .route("/server-campaigns/{id}", get(server_campaigns::detail))
        .route(
            "/server-campaigns/{id}/definition",
            put(server_campaigns::edit),
        )
        .route(
            "/server-campaigns/{id}/commands",
            post(server_campaigns::command),
        )
        .route(
            "/server-campaigns/{id}/events",
            get(server_campaigns::events),
        )
        .route(
            "/server-campaigns/pipeline/condition-fields",
            get(server_campaigns::pipeline::condition_fields),
        )
        .route(
            "/server-campaigns/pipeline/templates",
            get(server_campaigns::pipeline::templates),
        )
        .route(
            "/server-campaigns/pipeline/templates/{template_id}/{version}",
            get(server_campaigns::pipeline::template),
        )
        .route(
            "/server-campaigns/pipeline/validate",
            post(server_campaigns::pipeline::validate),
        )
        .route(
            "/server-campaigns/{id}/pipeline",
            get(server_campaigns::pipeline::detail).put(server_campaigns::pipeline::save),
        )
        .route(
            "/server-campaigns/{id}/pipeline/validate",
            post(server_campaigns::pipeline::validate_for_campaign),
        )
        .route(
            "/server-campaigns/{id}/pipeline/migrate",
            post(server_campaigns::pipeline::migrate),
        )
        .layer(DefaultBodyLimit::max(server_campaigns::BODY_LIMIT_BYTES))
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
            .merge(server_campaign_router())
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
                get(settings::get_runtime_config).put(settings::put_runtime_config),
            )
            .route(
                "/settings/operator-connectors",
                get(settings::get_operator_connectors),
            )
            .route(
                "/internal/escalation/emit",
                post(escalation::emit_escalation),
            )
            .route("/home/kpi-trends", get(home_metrics::home_kpi_trends)),
        state,
    )
}
