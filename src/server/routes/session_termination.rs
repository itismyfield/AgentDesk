use std::net::SocketAddr;

use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header::ORIGIN};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;

use super::{AppState, respond::Reply};
use crate::api_caller_observability::{AuthStrength, RequestPrincipal};
use crate::services::chat::external_sessions::{self, AdoptRequest, Refusal};
use crate::services::chat::session_termination::{OperatorTerminate, terminate_registered_session};
use crate::services::session_forwarding::is_forwarded_request;
use crate::services::session_host::operation_policy::terminate_enabled;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TerminateBody {
    session_key: String,
    execution_nonce: String,
    reason: String,
}

fn unavailable() -> Reply {
    refused(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "runtime unavailable",
    )
}

fn bad_request(detail: &str) -> Reply {
    refused(StatusCode::BAD_REQUEST, "bad_request", detail)
}

fn refused(status: StatusCode, result: &str, detail: &str) -> Reply {
    (
        status,
        Json(json!({"ok": false, "result": result, "detail": detail})),
    )
}

pub(super) async fn terminate(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    principal: Option<Extension<RequestPrincipal>>,
    headers: HeaderMap,
    body: Result<Json<TerminateBody>, JsonRejection>,
) -> Reply {
    if let Err(refusal) = local_operator(&state, peer, principal, &headers) {
        return refusal;
    }
    if !terminate_enabled() {
        return refused(StatusCode::CONFLICT, "disabled", "terminate disabled");
    }
    let Ok(Json(body)) = body else {
        return bad_request("invalid body");
    };
    if [&body.session_key, &body.execution_nonce, &body.reason]
        .iter()
        .any(|field| field.trim().is_empty())
    {
        return bad_request("empty field");
    }
    let (Some(registry), Some(pool)) = (state.health_registry.as_deref(), state.pg_pool.clone())
    else {
        return unavailable();
    };
    let request = OperatorTerminate {
        session_key: body.session_key.clone(),
        execution_nonce: body.execution_nonce.clone(),
    };
    let result = terminate_registered_session(registry, pool, request, body.reason).await;
    let (name, detail) = result.outcome();
    let status = status_of(name);
    let reply = json!({
        "ok": status == StatusCode::OK,
        "result": name,
        "detail": detail,
        "session_key": body.session_key,
        "execution_nonce": body.execution_nonce,
    });
    (status, Json(reply))
}

fn local_operator(
    state: &AppState,
    peer: SocketAddr,
    principal: Option<Extension<RequestPrincipal>>,
    headers: &HeaderMap,
) -> Result<(), Reply> {
    if !peer.ip().is_loopback() || headers.contains_key(ORIGIN) {
        return Err(refused(
            StatusCode::FORBIDDEN,
            "forbidden",
            "local operator only",
        ));
    }
    let token = state.config.server.auth_token.as_deref();
    let token_mode = token.is_some_and(|token| !token.is_empty());
    if !principal
        .is_some_and(|Extension(p)| !token_mode || p.auth_strength == AuthStrength::ServerAdmin)
    {
        return Err(refused(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "operator Bearer required",
        ));
    }
    Ok(())
}

fn status_of(result: &str) -> StatusCode {
    match result {
        "retired" => StatusCode::OK,
        "indeterminate" => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::CONFLICT,
    }
}

fn reply(result: Result<Value, Refusal>) -> Result<Json<Value>, Reply> {
    result.map(Json).map_err(|refusal| {
        refused(
            StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::CONFLICT),
            refusal.code,
            &refusal.detail,
        )
    })
}

fn operator_pool<'a>(
    state: &'a AppState,
    peer: SocketAddr,
    principal: Option<Extension<RequestPrincipal>>,
    headers: &HeaderMap,
) -> Result<&'a PgPool, Reply> {
    local_operator(state, peer, principal, headers)?;
    state.pg_pool_ref().ok_or_else(unavailable)
}

pub(super) async fn adopt(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    principal: Option<Extension<RequestPrincipal>>,
    headers: HeaderMap,
    body: Result<Json<AdoptRequest>, JsonRejection>,
) -> Result<Json<Value>, Reply> {
    let pool = operator_pool(&state, peer, principal, &headers)?;
    let Json(request) = body.map_err(|error| bad_request(&error.body_text()))?;
    if is_forwarded_request(&headers) {
        return Err(bad_request("bind from this process only"));
    }
    let pool = pool.clone();
    let registry = state.health_registry.clone().ok_or_else(unavailable)?;
    let work = async move { external_sessions::adopt(registry.as_ref(), &pool, request).await };
    reply(
        tokio::spawn(work)
            .await
            .unwrap_or_else(|error| Err(Refusal::new(500, "indeterminate", error))),
    )
}

pub(super) async fn list(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    principal: Option<Extension<RequestPrincipal>>,
    headers: HeaderMap,
) -> Result<Json<Value>, Reply> {
    let pool = operator_pool(&state, peer, principal, &headers)?;
    reply(external_sessions::list(pool).await)
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UnbindQuery {
    pid: Option<u32>,
}

pub(super) async fn unbind(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    principal: Option<Extension<RequestPrincipal>>,
    headers: HeaderMap,
    thread: Result<Path<String>, PathRejection>,
    query: Result<Query<UnbindQuery>, QueryRejection>,
) -> Result<Json<Value>, Reply> {
    let pool = operator_pool(&state, peer, principal, &headers)?;
    if let (Ok(Path(key)), Ok(Query(q))) = (&thread, &query)
        && let Some(pid) = q.pid
        && key == "self"
        && !is_forwarded_request(&headers)
    {
        return reply(external_sessions::binding::release_self(pool, pid).await);
    }
    let thread = thread.ok().and_then(|Path(key)| key.parse::<u64>().ok());
    let (Some(thread @ 1..), Ok(Query(UnbindQuery { pid: None }))) = (thread, query) else {
        return Err(bad_request("invalid thread id or query"));
    };
    reply(
        external_sessions::binding::request(pool, &thread.to_string())
            .await
            .unwrap_or_else(|| Err(Refusal::new(404, "not_bound", thread))),
    )
}

#[cfg(test)]
#[path = "session_termination_tests.rs"]
pub(super) mod tests;
