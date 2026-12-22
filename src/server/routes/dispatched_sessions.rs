use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};

use super::AppState;
use super::respond::{POOL_UNAVAILABLE, error, ok};
use crate::error::{AppError, AppResult, ErrorCode};

pub use crate::services::dispatched_sessions::{
    DeleteSessionQuery, ForceKillOptions, HookSessionBody, HookSessionQuery, KillTmuxOptions,
    ListDispatchedSessionsQuery, TmuxOutputQuery, UpdateDispatchedSessionBody,
};

/// GET /api/dispatched-sessions
pub async fn list_dispatched_sessions(
    State(state): State<AppState>,
    Query(params): Query<ListDispatchedSessionsQuery>,
) -> AppResult<(StatusCode, Json<impl serde::Serialize>)> {
    crate::services::dispatched_sessions::list_dispatched_sessions(State(state), Query(params))
        .await
}

/// POST /api/dispatched-sessions/webhook — upsert session from dcserver
pub async fn hook_session(
    State(state): State<AppState>,
    Query(query): Query<HookSessionQuery>,
    Json(body): Json<HookSessionBody>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    crate::services::dispatched_sessions::hook_session_with_query(
        State(state),
        Query(query),
        Json(body),
    )
    .await
}

/// DELETE /api/dispatched-sessions/cleanup — manual: delete disconnected sessions
pub async fn cleanup_sessions(
    State(state): State<AppState>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    crate::services::dispatched_sessions::cleanup_sessions(State(state)).await
}

/// DELETE /api/dispatched-sessions/gc-threads — periodic: delete stale thread sessions
pub async fn gc_thread_sessions(
    State(state): State<AppState>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    crate::services::dispatched_sessions::gc_thread_sessions(State(state)).await
}

/// DELETE /api/dispatched-sessions/webhook — delete a session by session_key
pub async fn delete_session(
    State(state): State<AppState>,
    Query(params): Query<DeleteSessionQuery>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    crate::services::dispatched_sessions::delete_session(State(state), Query(params)).await
}

/// GET /api/dispatched-sessions/claude-session-id?session_key=...
pub async fn get_claude_session_id(
    State(state): State<AppState>,
    Query(params): Query<DeleteSessionQuery>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    crate::services::dispatched_sessions::get_claude_session_id(State(state), Query(params)).await
}

/// POST /api/dispatched-sessions/clear-stale-session-id
pub async fn clear_stale_session_id(
    State(state): State<AppState>,
    Json(body): Json<serde_json::Value>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    crate::services::dispatched_sessions::clear_stale_session_id(State(state), Json(body)).await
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

/// PATCH /api/dispatched-sessions/:id
pub async fn update_dispatched_session(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(body): Json<UpdateDispatchedSessionBody>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    crate::services::dispatched_sessions::update_dispatched_session(
        State(state),
        Path(id),
        Json(body),
    )
    .await
}

/// GET /api/sessions/{id}/tmux-output?lines=N
pub async fn tmux_output(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(params): Query<TmuxOutputQuery>,
) -> (StatusCode, Json<serde_json::Value>) {
    crate::services::dispatched_sessions::tmux_output(
        State(state),
        headers,
        Path(id),
        Query(params),
        crate::services::discord::admin_host_guard::session_key_refusal_port,
        false,
    )
    .await
}

/// GET /api/sessions/{id}/output?lines=N
pub async fn session_output(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Query(params): Query<TmuxOutputQuery>,
) -> (StatusCode, Json<serde_json::Value>) {
    crate::services::dispatched_sessions::tmux_output(
        State(state),
        headers,
        Path(id),
        Query(params),
        crate::services::discord::admin_host_guard::session_key_refusal_port,
        true,
    )
    .await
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
    let media = headers.get("content-type").and_then(|v| v.to_str().ok());
    if matches!(media, Some(CLI_MEDIA | FORWARD_MEDIA)) {
        let context = crate::services::session_forwarding::ForwardCallerContext::from(&state);
        let permit = match LegacyPermit::authorize(&context, &session_key, request).await {
            Ok(permit) => permit,
            Err(reply) => return reply.into_response(),
        };
        return dispatched_sessions::force_kill_cli(&state, &headers, &session_key, permit)
            .await
            .into_response();
    }
    let body = match Json::<ForceKillOptions>::from_request(request, &state).await {
        Ok(body) => body,
        Err(error) => return error.into_response(),
    };
    dispatched_sessions::force_kill_session(State(state), headers, Path(session_key), body)
        .await
        .into_response()
}

/// Read-only capability check for a bounded idle-cleanup page.
pub(crate) async fn idle_cleanup_candidates(
    state: State<AppState>,
    headers: HeaderMap,
    page: Json<crate::services::dispatched_sessions::CandidatePage>,
) -> Result<
    Json<crate::services::dispatched_sessions::CandidateReply>,
    (StatusCode, Json<serde_json::Value>),
> {
    crate::services::dispatched_sessions::idle_cleanup_candidates(state, headers, page).await
}

/// POST /api/sessions/{session_key}/kill-tmux
pub async fn kill_tmux_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_key): Path<String>,
    Json(body): Json<KillTmuxOptions>,
) -> (StatusCode, Json<serde_json::Value>) {
    crate::services::dispatched_sessions::kill_tmux_session(
        State(state),
        headers,
        Path(session_key),
        Json(body),
    )
    .await
}

pub(crate) fn precondition_changed_response(
    session_key: &str,
    diagnostic: crate::services::stale_turn_reconciler::PreconditionDiagnostic,
) -> (StatusCode, serde_json::Value) {
    (
        StatusCode::CONFLICT,
        serde_json::json!({
            "ok": false,
            "session_key": session_key,
            "reconciled": false,
            "reason": "precondition_changed",
            "retry": true,
            "message": "session state changed during reconciliation; retry to evaluate a fresh snapshot",
            "diagnostic_at": "after_failed_update",
            "diagnostic": diagnostic,
        }),
    )
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct ReconcileStaleTurnResponse {
    ok: bool,
    session_key: String,
    reconciled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    status: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    mailbox_foreground_released: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    mailbox_release_verdict: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    qualification: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    reason: Option<&'static str>,
}

/// POST /api/sessions/{session_key}/reconcile-stale-turn
pub async fn reconcile_stale_turn(
    State(state): State<AppState>,
    Path(session_key): Path<String>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = state.pg_pool.as_ref().ok_or_else(|| {
        AppError::internal("Postgres pool unavailable").with_code(ErrorCode::Database)
    })?;
    // An alias names the row; the reconcile and the mailbox release follow its current primary.
    let session_key =
        crate::services::dispatched_sessions::current_session_key_pg(pool, &session_key)
            .await
            .map_err(AppError::database)?;
    let outcome =
        crate::services::stale_turn_reconciler::reconcile_stale_turn_by_key_pg(pool, &session_key)
            .await
            .map_err(|error| AppError::database(format!("reconcile stale turn: {error}")))?;

    match outcome {
        crate::services::stale_turn_reconciler::SessionReconcileOutcome::Reconciled(
            qualification,
        ) => {
            // The mailbox foreground anchor, not the row, holds the channel: release it too,
            // through the guarded authority that cannot take a live turn's anchor.
            let release = match crate::domain::session_identity::tmux_name_from_session_key(&session_key) {
                Some(tmux_name) => {
                    crate::services::discord::health::release_zombie_foreground_turn_by_tmux_name(
                        state.health_registry.as_deref(),
                        &tmux_name,
                        "reconcile_stale_turn",
                    )
                    .await
                }
                None => crate::services::discord::zombie_foreground_release::ZombieForegroundReleaseOutcome::default(),
            };
            Ok(ok(serde_json::json!(ReconcileStaleTurnResponse {
                ok: true,
                session_key,
                reconciled: true,
                status: Some("idle"),
                mailbox_foreground_released: Some(release.released),
                mailbox_release_verdict: Some(release.verdict_str()),
                qualification: Some(qualification.as_str()),
                reason: None,
            })))
        }
        crate::services::stale_turn_reconciler::SessionReconcileOutcome::Unchanged => {
            Ok(ok(serde_json::json!(ReconcileStaleTurnResponse {
                ok: true,
                session_key,
                reconciled: false,
                status: None,
                mailbox_foreground_released: None,
                mailbox_release_verdict: None,
                qualification: None,
                reason: Some(
                    "session is live, or has an inflight turn record, \
                     or its tmux evidence was not terminal"
                ),
            })))
        }
        crate::services::stale_turn_reconciler::SessionReconcileOutcome::PreconditionChanged(
            diagnostic,
        ) => {
            let (status, body) = precondition_changed_response(&session_key, diagnostic);
            Ok((status, Json(body)))
        }
        crate::services::stale_turn_reconciler::SessionReconcileOutcome::NotFound => {
            Err(AppError::not_found("session not found"))
        }
    }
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
