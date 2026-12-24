use std::sync::Arc;

use axum::{
    Router,
    http::{HeaderMap, HeaderValue, header},
    response::Response,
    routing::{get, patch},
};
use serde::Serialize;

use super::super::{
    ApiRouter, AppState, calendar, etag, my_tasks, protected_api_domain,
    request_actor::DashboardState,
};
use crate::{config::Config, error::AppResult};

#[derive(Clone)]
pub(in crate::server::routes) struct Site {
    pub(in crate::server::routes) dashboard: DashboardState,
    pub(in crate::server::routes) config: Arc<Config>,
}

pub(in crate::server::routes) fn revalidated(
    headers: &HeaderMap,
    value: impl Serialize,
) -> AppResult<Response> {
    let mut response = etag::revalidated(headers, value)?;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    response
        .headers_mut()
        .append(header::VARY, HeaderValue::from_static("Cookie"));
    Ok(response)
}

pub(crate) fn router(state: AppState) -> ApiRouter {
    let site = Site {
        dashboard: DashboardState::new(state.pg_pool.clone(), state.config.discord.owner_id),
        config: Arc::clone(&state.config),
    };
    let routes = Router::new()
        .route(
            "/calendar/entries",
            get(calendar::list).post(calendar::create),
        )
        .route(
            "/calendar/entries/{id}",
            patch(calendar::patch).delete(calendar::delete),
        )
        .route("/my-tasks", get(my_tasks::list).post(my_tasks::create))
        .route(
            "/my-tasks/{task_id}",
            patch(my_tasks::update).delete(my_tasks::remove),
        )
        .with_state(site);
    protected_api_domain(routes, state)
}
