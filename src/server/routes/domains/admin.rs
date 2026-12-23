use axum::{
    Router,
    extract::DefaultBodyLimit,
    middleware::map_response,
    routing::{get, patch, post, put},
};

use super::super::projects::{self, Site};
use super::super::{
    ApiRouter, AppState, campaigns, protected_api_domain, release_notes, settings, stats,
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
            patch(campaigns::patch_node),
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

fn project_router() -> Router<Site> {
    Router::new()
        .route("/workspaces", get(projects::workspaces))
        .route("/workspaces/{id}/tools", get(projects::tools))
        .route("/projects", get(projects::list).post(projects::create))
        .route("/projects/{id}", get(projects::get).patch(projects::patch))
        .route(
            "/projects/{id}/pipeline",
            get(projects::pipeline).put(projects::save),
        )
        .route(
            "/projects/{id}/pipeline/revisions",
            get(projects::revisions),
        )
        .route(
            "/projects/{id}/pipeline/revisions/{revision}",
            get(projects::revision),
        )
        .route(
            "/projects/{id}/items",
            get(projects::items::list).post(projects::items::create),
        )
        .route(
            "/projects/{id}/items/{item}",
            get(projects::items::get).patch(projects::items::patch),
        )
        .route(
            "/projects/{id}/items/{item}/move",
            post(projects::items::transfer),
        )
        .route(
            "/projects/{id}/items/{item}/repin",
            post(projects::items::repin),
        )
        .route(
            "/projects/{id}/items/{item}/actions",
            post(projects::items::act),
        )
        .route(
            "/projects/{id}/items/{item}/runs",
            post(projects::items::start),
        )
        .route(
            "/projects/{id}/items/{item}/ask",
            post(projects::items::ask),
        )
        .route(
            "/projects/{id}/evals",
            get(projects::runs::evaluated).post(projects::runs::evaluate),
        )
        .route("/projects/{id}/stop", post(projects::stop))
        .route("/projects/{id}/resume", post(projects::resume))
        .route("/projects/{id}/stages/{stage}/owner", put(projects::own))
        .route("/projects/{id}/shadow", get(projects::shadow))
        .route("/projects/{id}/next", get(projects::runs::next))
        .route("/project-runs", get(projects::runs::list))
        .route("/project-runs/{run}", get(projects::runs::get))
        .route("/project-runs/{run}/result", post(projects::runs::submit))
        .route("/project-artifacts", put(projects::artifacts::put))
        .route("/project-artifacts/{hash}", get(projects::artifacts::get))
}

pub(crate) fn router(state: AppState) -> ApiRouter {
    let pool = state.pg_pool.clone();
    let site = Site::new(
        pool,
        state.config.clone(),
        state.cluster_instance_id.clone(),
        state.health_registry.clone().map(|bots| bots as _),
    );
    protected_api_domain(
        Router::new()
            .merge(campaign_router())
            .merge(project_router().with_state(site))
            .route(
                "/campaigns/{id}/deploy-check/events",
                post(campaigns::deploy_checks::event).layer(DefaultBodyLimit::max(
                    campaigns::deploy_checks::BODY_LIMIT_BYTES,
                )),
            )
            .merge(release_notes_router())
            .route("/stats", get(stats::get_stats))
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
            ),
        state,
    )
}
