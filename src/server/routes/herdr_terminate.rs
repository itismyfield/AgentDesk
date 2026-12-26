use std::net::SocketAddr;

use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, header::ORIGIN};
use axum::{Extension, Json};
use poise::serenity_prelude::ChannelId;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;

use super::{AppState, auth::is_tailnet_peer};
use crate::api_caller_observability::{AuthStrength, RequestPrincipal};
use crate::services::discord::external_adopt::{self, AdoptRequest, Refusal, UnbindCause};
use crate::services::discord::herdr_terminate::{OperatorTerminate, terminate_registered_herdr};
use crate::services::provider::ProviderKind;
use crate::services::session_forwarding::{
    ForwardCallerContext, ForwardResolution, enforce_receiver_fence, forward_json_response,
    forwarder_is_at, is_forwarded_request, resolve_forward_target, trusted_request,
};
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

async fn from_registered_node(state: &AppState, peer: SocketAddr, headers: &HeaderMap) -> bool {
    let Some(pool) = state.pg_pool.as_ref() else {
        return false;
    };
    is_tailnet_peer(Some(peer))
        && !headers.contains_key(ORIGIN)
        && forwarder_is_at(&ForwardCallerContext::from(state), headers, peer.ip(), pool).await
}

fn status_of(result: &str) -> StatusCode {
    match result {
        "retired" => StatusCode::OK,
        "indeterminate" => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::CONFLICT,
    }
}

const ROUTE: &str = "/api/sessions/adopt-external";

struct Caller<'a> {
    state: &'a AppState,
    pool: &'a PgPool,
    headers: HeaderMap,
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
    async fn admit(
        state: &'a AppState,
        peer: SocketAddr,
        principal: Option<Extension<RequestPrincipal>>,
        headers: HeaderMap,
        from_nodes: bool,
    ) -> Result<Self, Reply> {
        if from_nodes && is_forwarded_request(&headers) {
            let node = match authenticated(state, principal) {
                Some(AuthStrength::ServerAdmin) => true,
                Some(_) => from_registered_node(state, peer, &headers).await,
                None => false,
            };
            if !node {
                return Err(refused(
                    StatusCode::UNAUTHORIZED,
                    "unauthorized",
                    "cluster node required",
                ));
            }
        } else {
            local_operator(state, peer, principal, &headers)?;
        }
        let Some(pool) = state.pg_pool.as_ref() else {
            return Err(refused(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "runtime unavailable",
            ));
        };
        Ok(Self {
            state,
            pool,
            headers,
        })
    }

    async fn forwarded(
        &self,
        node: Option<&str>,
        (method, path): (Method, &str),
        body: Option<&AdoptRequest>,
    ) -> Option<Reply> {
        let local = self.state.cluster_instance_id.as_deref();
        if is_forwarded_request(&self.headers) {
            return enforce_receiver_fence(&self.headers, node, local).err();
        }
        let context = ForwardCallerContext::from(self.state);
        let target = match resolve_forward_target(&context, node, self.pool).await {
            ForwardResolution::Local => return None,
            ForwardResolution::Unavailable { status, body } => return Some((status, Json(body))),
            ForwardResolution::Forward(target) => target,
        };
        let request = match trusted_request(&context, &target, method, path) {
            Ok(request) => request,
            Err(refusal) => return Some(refusal),
        };
        let request = match body {
            Some(body) => request.json(body),
            None => request,
        };
        Some(forward_json_response(request, "adopt-external", &target).await)
    }
}

pub(super) async fn adopt(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    principal: Option<Extension<RequestPrincipal>>,
    headers: HeaderMap,
    body: Result<Json<AdoptRequest>, JsonRejection>,
) -> Reply {
    let caller = match Caller::admit(&state, peer, principal, headers, true).await {
        Ok(caller) => caller,
        Err(refusal) => return refusal,
    };
    let request = match body {
        Ok(Json(request)) => request,
        Err(error) => {
            return refused(StatusCode::BAD_REQUEST, "bad_request", &error.body_text());
        }
    };
    if let Some(pid) = request.pid {
        if is_forwarded_request(&caller.headers)
            || request.node.is_some()
            || request.endpoint.is_some()
            || request.pane_id.is_some()
            || request.session_id.is_some()
            || request.thread_id.is_some()
        {
            return refused(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "bind from this process only",
            );
        }
        let Some(registry) = state.health_registry.clone() else {
            return refused(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "no runtime");
        };
        let pool = caller.pool.clone();
        return detached(async move {
            external_adopt::binding::bind(registry.as_ref(), &pool, pid, request).await
        })
        .await;
    }
    if let Err(refusal) = request.check() {
        return reply(Err(refusal));
    }
    let node = request.node.clone();
    let node = node
        .as_deref()
        .map(str::trim)
        .filter(|node| !node.is_empty());
    if let Some(answer) = caller
        .forwarded(node, (Method::POST, ROUTE), Some(&request))
        .await
    {
        return answer;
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
    match Caller::admit(&state, peer, principal, headers, false).await {
        Ok(caller) => reply(external_adopt::list(caller.pool).await),
        Err(refusal) => refusal,
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UnbindQuery {
    pid: Option<u32>,
    #[serde(default)]
    force_offline: bool,
}

pub(super) async fn unbind(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    principal: Option<Extension<RequestPrincipal>>,
    headers: HeaderMap,
    thread: Result<Path<String>, PathRejection>,
    query: Result<Query<UnbindQuery>, QueryRejection>,
) -> Reply {
    let force_offline = query.as_ref().is_ok_and(|Query(query)| query.force_offline);
    let caller = match Caller::admit(&state, peer, principal, headers, !force_offline).await {
        Ok(caller) => caller,
        Err(refusal) => return refusal,
    };
    if let (
        Ok(Path(key)),
        Ok(Query(UnbindQuery {
            pid: Some(pid),
            force_offline: false,
        })),
    ) = (&thread, &query)
        && key == "self"
        && !is_forwarded_request(&caller.headers)
    {
        return reply(external_adopt::binding::release_self(caller.pool, *pid).await);
    }
    let thread = thread.ok().and_then(|Path(key)| key.parse::<u64>().ok());
    let (Some(thread @ 1..), Ok(Query(UnbindQuery { pid: None, .. }))) = (thread, query) else {
        return refused(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "invalid thread id or query",
        );
    };
    let channel = ChannelId::new(thread);
    if force_offline {
        return reply(external_adopt::unbind_offline(caller.pool, channel).await);
    }
    if let Some(result) = external_adopt::binding::request(caller.pool, &thread.to_string()).await {
        return reply(result);
    }
    let record = match external_adopt::adopted_row(caller.pool, channel).await {
        Ok((_, record)) => record,
        Err(refusal) => return reply(Err(refusal)),
    };
    let node = Some(record.owner.owner_node.as_str());
    let path = format!("{ROUTE}/{thread}");
    if let Some(answer) = caller.forwarded(node, (Method::DELETE, &path), None).await {
        return answer;
    }
    let parent = record
        .external()
        .and_then(|adoption| adoption.parent_channel_id.parse().ok())
        .map(ChannelId::new);
    let provider = ProviderKind::from_str(&record.owner.provider);
    let shared = match (provider, parent, &state.health_registry) {
        (Some(provider), Some(parent), Some(registry)) => {
            registry
                .shared_for_provider_on_channel(&provider, parent)
                .await
        }
        _ => None,
    };
    let Some(shared) = shared else {
        return refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "no runtime owns the adopted thread",
        );
    };
    let pool = caller.pool.clone();
    detached(
        async move { external_adopt::unbind(&shared, &pool, channel, UnbindCause::Operator).await },
    )
    .await
}

#[cfg(test)]
#[path = "herdr_terminate_tests.rs"]
pub(super) mod tests;
