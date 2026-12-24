use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};

use super::AppState;
use super::respond::{POOL_UNAVAILABLE, Reply, error, ok};
use crate::error::{AppError, AppResult, ErrorCode};

use crate::services::dispatched_sessions as service;
pub use crate::services::dispatched_sessions::{
    DeleteSessionQuery, ForceKillOptions, HookSessionBody, HookSessionQuery, IdleCleanupOptions,
    ListDispatchedSessionsQuery, SessionOutputQuery,
};

/// GET /api/dispatched-sessions
pub async fn list_dispatched_sessions(
    State(state): State<AppState>,
    Query(params): Query<ListDispatchedSessionsQuery>,
) -> AppResult<(StatusCode, Json<impl serde::Serialize>)> {
    crate::services::dispatched_sessions::list_dispatched_sessions(
        State(state),
        Query(params),
        crate::services::discord::health::turn_busy,
    )
    .await
}

pub async fn hook_session(
    state: State<AppState>,
    query: Query<HookSessionQuery>,
    body: Json<HookSessionBody>,
) -> AppResult<Reply> {
    service::hook_session_with_query(state, query, body).await
}

pub async fn delete_session(
    state: State<AppState>,
    query: Query<DeleteSessionQuery>,
) -> AppResult<Reply> {
    service::delete_session(state, query).await
}

pub async fn get_claude_session_id(
    state: State<AppState>,
    query: Query<DeleteSessionQuery>,
) -> AppResult<Reply> {
    service::get_claude_session_id(state, query).await
}

pub async fn clear_stale_session_id(
    state: State<AppState>,
    body: Json<serde_json::Value>,
) -> AppResult<Reply> {
    service::clear_stale_session_id(state, body).await
}

pub async fn session_output(
    state: State<AppState>,
    headers: HeaderMap,
    id: Path<i64>,
    query: Query<SessionOutputQuery>,
) -> Reply {
    service::session_output(state, headers, id, query).await
}

pub(crate) async fn idle_cleanup_candidates(
    state: State<AppState>,
    headers: HeaderMap,
    page: Json<service::CandidatePage>,
) -> Result<Json<service::CandidateReply>, Reply> {
    service::idle_cleanup_candidates(state, headers, page).await
}

pub async fn cleanup_idle_session(
    state: State<AppState>,
    headers: HeaderMap,
    session_key: Path<String>,
    body: Json<IdleCleanupOptions>,
) -> Reply {
    service::cleanup_idle_session(state, headers, session_key, body).await
}

/// POST /api/dispatched-sessions/clear-session-id
pub async fn clear_session_id_by_key(
    State(state): State<AppState>,
    Json(body): Json<serde_json::Value>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let key = body
        .get("session_key")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| AppError::bad_request("session_key required"))?;
    let pool = state
        .pg_pool_ref()
        .ok_or_else(|| AppError::database("postgres pool unavailable"))?;
    let (tx, cleared) =
        crate::db::dispatched_sessions::clear_session_id_by_key_pg(pool, key, false)
            .await
            .map_err(AppError::database)?;
    if let Some(row) = &cleared
        && row.identity_kind.as_deref() == Some(crate::db::dispatched_session_canonical_identity::SessionIdentityKind::DiscordChannel.as_str())
        && row.channel.as_deref().is_some_and(|id| !id.is_empty())
    {
        let registry = state
            .health_registry
            .as_ref()
            .ok_or_else(|| AppError::internal("health registry unavailable"))?;
        registry
            .invalidate_selector(row)
            .await
            .map_err(AppError::internal)?;
    }
    tx.commit()
        .await
        .map_err(|error| AppError::database(error.to_string()))?;
    Ok((
        StatusCode::OK,
        Json(serde_json::json!({"cleared": u64::from(cleared.is_some())})),
    ))
}

/// POST /api/sessions/{session_key}/force-kill
pub async fn force_kill_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_key): Path<String>,
    request: axum::extract::Request,
) -> axum::response::Response {
    use crate::services::cluster::node_registry::force_kill::{
        CLI_MEDIA, FORWARD_MEDIA, LegacyPermit,
    };
    use crate::services::dispatched_sessions;
    use axum::{extract::FromRequest, response::IntoResponse};
    let caller = crate::api_caller_observability::RequestPrincipal::audit_caller(
        request.extensions().get(),
        &headers,
    );
    let media = headers.get("content-type").and_then(|v| v.to_str().ok());
    if matches!(media, Some(CLI_MEDIA | FORWARD_MEDIA)) {
        let context = crate::services::session_forwarding::ForwardCallerContext::from(&state);
        let permit = match LegacyPermit::authorize(&context, &session_key, request).await {
            Ok(permit) => permit,
            Err(reply) => return reply.into_response(),
        };
        return dispatched_sessions::force_kill_cli(&state, &headers, &session_key, permit, caller)
            .await
            .into_response();
    }
    let body = match Json::<ForceKillOptions>::from_request(request, &state).await {
        Ok(body) => body,
        Err(error) => return error.into_response(),
    };
    dispatched_sessions::force_kill_session(State(state), headers, Path(session_key), body, caller)
        .await
        .into_response()
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub(crate) struct SessionReconcileResponse {
    ok: bool,
    session_key: String,
    reconciled: bool,
    reason: &'static str,
}

pub async fn reconcile_stale_turn(
    State(state): State<AppState>,
    Path(session_key): Path<String>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = state.pg_pool.as_ref().ok_or_else(|| {
        AppError::internal("Postgres pool unavailable").with_code(ErrorCode::Database)
    })?;
    let row =
        crate::db::dispatched_sessions::termination::load_force_kill_session_pg(pool, &session_key)
            .await
            .map_err(|error| AppError::internal(error).with_code(ErrorCode::Database))?
            .ok_or_else(|| AppError::not_found("session not found"))?;
    Ok(ok(serde_json::json!(SessionReconcileResponse {
        ok: true,
        session_key: row.0,
        reconciled: false,
        reason: "no_terminal_host_witness",
    })))
}

/// POST /api/sessions/{session_key}/resume-previous
pub async fn resume_previous_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_key): Path<String>,
    Json(body): Json<crate::services::session_resume::ResumePreviousOptions>,
) -> (StatusCode, Json<serde_json::Value>) {
    let Some(pool) = state.pg_pool_ref() else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, POOL_UNAVAILABLE);
    };
    let forward_context = crate::services::session_forwarding::ForwardCallerContext::from(&state);
    let ports = crate::services::discord::health::resume_ports(state.health_registry.as_deref());
    crate::services::session_resume::dispatch_resume_previous(
        pool,
        ports,
        &forward_context,
        Some(&headers),
        &session_key,
        &body,
    )
    .await
}

// Unix-gated: the witness installs a fake `tmux` on PATH, which needs
// `PermissionsExt::set_mode`. Same gate as `platform::tmux::timeout_tests`,
// which stubs the probe the same way.
#[cfg(all(test, unix))]
#[path = "dispatched_sessions_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
pub(crate) use tests::scan_repeated_idle_refusal;
