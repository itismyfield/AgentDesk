use axum::{
    Router,
    extract::DefaultBodyLimit,
    middleware::{from_fn, from_fn_with_state, map_response},
    routing::{get, patch, post, put},
};

use super::super::projects::{self, Site};
use super::super::{
    ApiRouter, AppState, campaigns, protected_api_domain, release_notes, settings, stats,
};
use crate::server::dashboard_reads::{
    ONLY_WHILE_READING, Topic, Topics, count_own_writes, seat_own_writes, shared,
};

const PROJECT: Topics = &[Topic::Project, Topic::User];
const PROJECT_ITEMS: Topics = &[Topic::Project, Topic::Agent];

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
            get(release_notes::list)
                .put(release_notes::put)
                .layer(from_fn(count_own_writes)),
        )
        .route("/release-notes/{id}", get(release_notes::get))
        .layer(DefaultBodyLimit::max(release_notes::BODY_LIMIT_BYTES))
        .route(
            "/release-notes/assets/{name}",
            get(release_notes::assets::get).put(release_notes::assets::put),
        )
}

fn project_router() -> Router<Site> {
    Router::new()
        .route(
            "/workspaces",
            get(projects::workspaces).layer(from_fn_with_state(PROJECT, shared)),
        )
        .route("/workspaces/{id}/tools", get(projects::tools))
        .route(
            "/projects",
            get(projects::list)
                .post(projects::create)
                .layer(from_fn_with_state(PROJECT, shared)),
        )
        .route(
            "/projects/{id}",
            get(projects::get)
                .patch(projects::patch)
                .layer(from_fn_with_state(PROJECT, shared)),
        )
        .route(
            "/projects/{id}/pipeline",
            get(projects::pipeline)
                .put(projects::save)
                .layer(from_fn_with_state(PROJECT, shared)),
        )
        .route(
            "/projects/{id}/pipeline/revisions",
            get(projects::revisions).layer(from_fn_with_state(PROJECT, shared)),
        )
        .route(
            "/projects/{id}/pipeline/revisions/{revision}",
            get(projects::revision).layer(from_fn_with_state(PROJECT, shared)),
        )
        .route(
            "/projects/{id}/items",
            get(projects::items::list)
                .post(projects::items::create)
                .layer(from_fn_with_state(PROJECT_ITEMS, shared)),
        )
        .route(
            "/projects/{id}/items/{item}",
            get(projects::items::get)
                .patch(projects::items::patch)
                .layer(from_fn_with_state(ONLY_WHILE_READING, shared)),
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
            "/projects/{id}/evals",
            get(projects::runs::evaluated).post(projects::runs::evaluate),
        )
        .route(
            "/projects/{id}/items/{item}/waiting",
            put(projects::items::hold),
        )
        .route("/projects/{id}/sync", post(projects::sync))
        .route("/projects/{id}/stop", post(projects::stop))
        .route("/projects/{id}/resume", post(projects::resume))
        .route("/projects/{id}/stages/{stage}/owner", put(projects::own))
        .route("/projects/{id}/shadow", get(projects::shadow))
        .route("/projects/{id}/next", get(projects::runs::next))
        .route_layer(from_fn(count_own_writes))
        .route_layer(from_fn(seat_own_writes))
}

pub(crate) fn router(state: AppState) -> ApiRouter {
    protected_api_domain(
        Router::new()
            .merge(campaign_router())
            .merge(project_router().with_state(Site::from(&state)))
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
