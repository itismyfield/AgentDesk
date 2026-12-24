use std::sync::Arc;

use axum::{
    http::{HeaderMap, HeaderValue, header},
    response::Response,
};
use serde::Serialize;

use super::{etag, request_actor::DashboardState};
use crate::{app_state::AppState, config::Config, error::AppResult};

#[derive(Clone)]
pub(super) struct Site {
    pub(super) dashboard: DashboardState,
    pub(super) config: Arc<Config>,
}

impl<R> From<&AppState<R>> for Site {
    fn from(state: &AppState<R>) -> Self {
        Self {
            dashboard: DashboardState::new(state.pg_pool.clone(), state.config.discord.owner_id),
            config: state.config.clone(),
        }
    }
}

pub(super) fn revalidated(headers: &HeaderMap, value: impl Serialize) -> AppResult<Response> {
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
