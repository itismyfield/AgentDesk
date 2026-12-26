use std::net::SocketAddr;

use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header::ORIGIN};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;

use super::AppState;
use crate::api_caller_observability::{AuthStrength, RequestPrincipal};
use crate::services::discord::external_adopt::{self, AdoptRequest, Refusal};
use crate::services::discord::herdr_terminate::{OperatorTerminate, terminate_registered_herdr};
use crate::services::session_forwarding::is_forwarded_request;
use crate::services::session_host::operation_policy::terminate_enabled;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TerminateBody {
    session_key: String,
    execution_nonce: String,
    reason: String,
    #[serde(default)]
    verify_by_pane: bool,
}

type Reply = (StatusCode, Json<Value>);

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
        return refused(StatusCode::BAD_REQUEST, "bad_request", "invalid body");
    };
    if [&body.session_key, &body.execution_nonce, &body.reason]
        .iter()
        .any(|field| field.trim().is_empty())
    {
        return refused(StatusCode::BAD_REQUEST, "bad_request", "empty field");
    }
    let (Some(registry), Some(pool)) = (state.health_registry.as_deref(), state.pg_pool.clone())
    else {
        return refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "runtime unavailable",
        );
    };
    let request = OperatorTerminate {
        session_key: body.session_key.clone(),
        execution_nonce: body.execution_nonce.clone(),
    };
    let result = if body.verify_by_pane {
        terminate_registered_herdr(registry, pool, request.verified_by_pane(), body.reason).await
    } else {
        terminate_registered_herdr(registry, pool, request, body.reason).await
    };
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
    if authenticated(state, principal).is_none() {
        return Err(refused(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "operator Bearer required",
        ));
    }
    Ok(())
}

fn authenticated(
    state: &AppState,
    principal: Option<Extension<RequestPrincipal>>,
) -> Option<AuthStrength> {
    let token = state.config.server.auth_token.as_deref();
    let token_mode = token.is_some_and(|token| !token.is_empty());
    principal
        .map(|Extension(principal)| principal.auth_strength)
        .filter(|strength| !token_mode || *strength == AuthStrength::ServerAdmin)
}

fn status_of(result: &str) -> StatusCode {
    match result {
        "retired" => StatusCode::OK,
        "indeterminate" => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::CONFLICT,
    }
}

struct Caller<'a> {
    pool: &'a PgPool,
}

fn reply(result: Result<Value, Refusal>) -> Reply {
    match result {
        Ok(body) => (StatusCode::OK, Json(body)),
        Err(refusal) => refused(
            StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::CONFLICT),
            refusal.code,
            &refusal.detail,
        ),
    }
}

async fn detached(work: impl Future<Output = Result<Value, Refusal>> + Send + 'static) -> Reply {
    match tokio::spawn(work).await {
        Ok(result) => reply(result),
        Err(error) => reply(Err(Refusal::new(500, "indeterminate", error))),
    }
}

impl<'a> Caller<'a> {
    fn admit(
        state: &'a AppState,
        peer: SocketAddr,
        principal: Option<Extension<RequestPrincipal>>,
        headers: &HeaderMap,
    ) -> Result<Self, Reply> {
        local_operator(state, peer, principal, headers)?;
        let Some(pool) = state.pg_pool.as_ref() else {
            return Err(refused(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "runtime unavailable",
            ));
        };
        Ok(Self { pool })
    }
}

pub(super) async fn adopt(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    principal: Option<Extension<RequestPrincipal>>,
    headers: HeaderMap,
    body: Result<Json<AdoptRequest>, JsonRejection>,
) -> Reply {
    let caller = match Caller::admit(&state, peer, principal, &headers) {
        Ok(caller) => caller,
        Err(refusal) => return refusal,
    };
    let request = match body {
        Ok(Json(request)) => request,
        Err(error) => {
            return refused(StatusCode::BAD_REQUEST, "bad_request", &error.body_text());
        }
    };
    if is_forwarded_request(&headers) {
        return refused(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "bind from this process only",
        );
    }
    let pool = caller.pool.clone();
    let Some(registry) = state.health_registry.clone() else {
        return refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "runtime unavailable",
        );
    };
    detached(async move { external_adopt::adopt(registry.as_ref(), &pool, request).await }).await
}

pub(super) async fn list(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    principal: Option<Extension<RequestPrincipal>>,
    headers: HeaderMap,
) -> Reply {
    match Caller::admit(&state, peer, principal, &headers) {
        Ok(caller) => reply(external_adopt::list(caller.pool).await),
        Err(refusal) => refusal,
    }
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
) -> Reply {
    let caller = match Caller::admit(&state, peer, principal, &headers) {
        Ok(caller) => caller,
        Err(refusal) => return refusal,
    };
    if let (Ok(Path(key)), Ok(Query(q))) = (&thread, &query)
        && let Some(pid) = q.pid
        && key == "self"
        && !is_forwarded_request(&headers)
    {
        return reply(external_adopt::binding::release_self(caller.pool, pid).await);
    }
    let thread = thread.ok().and_then(|Path(key)| key.parse::<u64>().ok());
    let (Some(thread @ 1..), Ok(Query(UnbindQuery { pid: None }))) = (thread, query) else {
        return refused(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "invalid thread id or query",
        );
    };
    reply(
        external_adopt::binding::request(caller.pool, &thread.to_string())
            .await
            .unwrap_or_else(|| Err(Refusal::new(404, "not_bound", thread))),
    )
}

#[cfg(test)]
#[path = "herdr_terminate_tests.rs"]
pub(super) mod tests;
