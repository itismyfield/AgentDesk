use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use tokio::time::Instant;

use super::{
    etag,
    request_actor::{DashboardState, SignedIn, session_token, signed_in},
};
use crate::server::dashboard_reads::{DashboardReads, Topics};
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

async fn viewer(
    reads: &DashboardReads,
    dashboard: &DashboardState,
    headers: &HeaderMap,
) -> Result<Option<SignedIn>, Response> {
    if session_token(headers).is_none() {
        return Ok(None);
    }
    let _seat = reads.seat(Instant::now()).await?;
    let session = signed_in(dashboard, headers).await;
    session.map_err(IntoResponse::into_response)
}

pub(super) async fn shared_per_owner(
    State((dashboard, topics)): State<(DashboardState, Topics)>,
    request: Request,
    next: Next,
) -> Response {
    let Some(reads) = DashboardReads::for_read(&request) else {
        return next.run(request).await;
    };
    let viewer = match viewer(&reads, &dashboard, request.headers()).await {
        Ok(viewer) => viewer,
        Err(response) => return response,
    };
    let owner = viewer.as_ref().filter(|viewer| viewer.is_owner);
    let owner = owner.map_or("", |viewer| viewer.user.discord_user_id.as_str());
    let response = reads.read(topics, owner, request, next).await;
    match viewer {
        Some(viewer) => viewer.answer(response),
        None => response,
    }
}
