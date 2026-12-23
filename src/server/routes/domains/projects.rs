use axum::Router;
use axum::routing::{get, post, put};

use super::super::{ApiRouter, AppState, projects, protected_api_domain};

pub(crate) fn router(state: AppState) -> ApiRouter {
    protected_api_domain(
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
            .route("/project-artifacts/{hash}", get(projects::artifacts::get)),
        state,
    )
}
