use axum::{
    Json,
    extract::{ConnectInfo, FromRequestParts, State},
    http::{HeaderMap, StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::net::SocketAddr;

use super::AppState;
use super::request_actor::{DashboardState, DeviceUser, device_user};
use crate::api_caller_observability::{AuthStrength, RequestPrincipal};
use crate::services::session_forwarding::is_forwarded_request;

pub(super) mod tailnet_peer;
pub(super) use tailnet_peer::is_tailnet_peer;

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub(super) struct DashboardSession {
    ok: bool,
    auth_enabled: bool,
    authenticated: bool,
    csrf_token: &'static str,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub(super) struct DashboardSocketTicket {
    ticket: String,
    expires_in: u64,
}

pub async fn get_session(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> impl IntoResponse {
    let auth_enabled = server_token(&state.config).is_some();
    let authenticated =
        dashboard_auth_strength(&state.config, req.headers(), peer_addr(req.extensions()))
            .is_some();
    (
        [
            ("cache-control", "no-store"),
            ("vary", "Authorization, Origin, Referer"),
        ],
        Json(DashboardSession {
            ok: true,
            auth_enabled,
            authenticated,
            csrf_token: "",
        }),
    )
}

pub(in crate::server) async fn issue_ws_ticket(
    axum::Extension(access): axum::Extension<crate::server::dashboard_auth::DashboardAccess>,
    device: Option<axum::Extension<DeviceUser>>,
    headers: HeaderMap,
) -> Response {
    let issued = match device {
        Some(axum::Extension(device)) => access.issue_to_device(device),
        None => access.issue(&headers),
    };
    match issued {
        Ok((ticket, expires_in)) => (
            [("cache-control", "no-store")],
            Json(DashboardSocketTicket { ticket, expires_in }),
        )
            .into_response(),
        Err(status) => (
            status,
            Json(json!({"error": "websocket ticket unavailable for this origin"})),
        )
            .into_response(),
    }
}

fn is_internal_loopback_path(path: &str) -> bool {
    path.starts_with("/hooks/")
        || path == "/dispatched-sessions/webhook"
        || path.starts_with("/internal/")
}

pub(in crate::server) fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
}

fn peer_addr(extensions: &axum::http::Extensions) -> Option<SocketAddr> {
    extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0)
}

fn is_loopback_peer(peer: Option<SocketAddr>) -> bool {
    peer.is_some_and(|addr| addr.ip().is_loopback())
}

fn direct_collector_metadata(req: &axum::extract::Request) -> bool {
    let headers = req.headers();
    let hosts = headers.get_all(axum::http::header::HOST);
    let mut hosts = hosts.iter();
    let host = hosts.next();
    let uri = req.uri().authority();
    let local = |a: &axum::http::uri::Authority| {
        !a.as_str().contains('@') && crate::utils::loopback_url::is_loopback_host(a.host())
    };
    (host.is_some() || uri.is_some())
        && hosts.next().is_none()
        && host.is_none_or(|h| {
            h.to_str()
                .ok()
                .and_then(|s| s.parse().ok())
                .as_ref()
                .is_some_and(local)
        })
        && uri.is_none_or(local)
        && !is_forwarded_request(headers)
        && direct_request_headers(headers)
}

fn direct_request_headers(headers: &HeaderMap) -> bool {
    !headers.keys().any(|name| {
        let key = name.as_str();
        matches!(
            key,
            "authorization" | "origin" | "referer" | "forwarded" | "via" | "x-real-ip"
        ) || key.starts_with("x-forwarded-")
            || key.starts_with("sec-fetch-")
            || key.starts_with("tailscale-")
    })
}

fn server_token(config: &crate::config::Config) -> Option<&str> {
    config
        .server
        .auth_token
        .as_deref()
        .filter(|s| !s.is_empty())
}

fn bearer_matches(headers: &HeaderMap, expected: &str) -> bool {
    extract_bearer(headers)
        .is_some_and(|token| crate::utils::auth::constant_time_token_eq(expected, token))
}

fn from_server(config: &crate::config::Config, headers: &HeaderMap) -> bool {
    server_token(config).is_some_and(|expected| bearer_matches(headers, expected))
}

pub(super) async fn from_peer_server(
    state: &AppState,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> bool {
    if server_token(&state.config).is_some() {
        return from_server(&state.config, headers);
    }
    match peer {
        Some(peer) => tailnet_peer::from_registered_node(state.into(), peer, headers).await,
        None => false,
    }
}

fn dashboard_auth_strength(
    config: &crate::config::Config,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<AuthStrength> {
    let Some(expected) = server_token(config) else {
        return Some(AuthStrength::None);
    };
    if bearer_matches(headers, expected) {
        return Some(AuthStrength::ServerAdmin);
    }
    if is_loopback_peer(peer)
        && headers
            .get(axum::http::header::ORIGIN)
            .or_else(|| headers.get(axum::http::header::REFERER))
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                crate::utils::loopback_url::is_loopback_url(v, Some(config.server.port))
            })
    {
        return Some(AuthStrength::Loopback);
    }
    None
}

fn unauthorized_response() -> Response {
    let body = json!({"error":"unauthorized","message":"Bearer token required"});
    (StatusCode::UNAUTHORIZED, Json(body)).into_response()
}

fn caller_not_allowed() -> Response {
    let body = json!({"ok": false, "error": "caller_not_allowed"});
    (StatusCode::FORBIDDEN, Json(body)).into_response()
}

async fn run_with_request_principal(
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
    auth_strength: AuthStrength,
) -> Response {
    let principal = RequestPrincipal::from_headers(req.headers(), auth_strength);
    req.extensions_mut().insert(principal);
    next.run(req).await
}

pub async fn auth_middleware(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let path = req.uri().path();
    let headers = req.headers().clone();
    let peer = peer_addr(req.extensions());

    let ingest = req.method() == axum::http::Method::POST && path == "/rate-limits/ingest";
    if is_internal_loopback_path(path) || ingest {
        if is_loopback_peer(peer) && (!ingest || direct_collector_metadata(&req)) {
            return run_with_request_principal(req, next, AuthStrength::Loopback).await;
        }
        if let Some(expected) = server_token(&state.config) {
            if bearer_matches(&headers, expected) {
                return run_with_request_principal(req, next, AuthStrength::ServerAdmin).await;
            }
        } else if tailnet_peer::allows(&req, peer) {
            tracing::debug!(method = %req.method(), route = path, auth_strength = "TailnetPeer",
                "node request authenticated");
            return run_with_request_principal(req, next, AuthStrength::TailnetPeer).await;
        }
        return unauthorized_response();
    }

    let Some(strength) = dashboard_auth_strength(&state.config, &headers, peer) else {
        return unauthorized_response();
    };
    if super::super::web_surface::cluster_setup::matches_path(path)
        && strength != AuthStrength::ServerAdmin
        && req
            .extensions()
            .get::<super::super::web_surface::cluster_setup::GuardedClusterSetup>()
            .is_none()
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error":"forbidden","code":"cluster_setup_not_allowed"})),
        )
            .into_response();
    }
    let mut req = req;
    let forwarded = crate::services::session_forwarding::is_forwarded_request(&headers);
    let operator = if forwarded {
        strength == AuthStrength::ServerAdmin
            && headers
                .get("x-agentdesk-dashboard-action")
                .is_some_and(|v| v == "1")
    } else if strength == AuthStrength::None {
        req.extensions()
            .get::<crate::api_caller_observability::SameOriginDashboard>()
            .is_some()
    } else {
        headers
            .get(axum::http::header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|origin| {
                (is_loopback_peer(peer)
                    && crate::utils::loopback_url::is_loopback_url(
                        origin,
                        Some(state.config.server.port),
                    ))
                    || (strength == AuthStrength::ServerAdmin
                        && headers
                            .get("sec-fetch-site")
                            .is_some_and(|v| v == "same-origin"))
            })
    };
    if operator && !headers.contains_key("x-agent-id") && !headers.contains_key("x-channel-id") {
        req.extensions_mut()
            .insert(crate::api_caller_observability::DashboardAction);
    }
    run_with_request_principal(req, next, strength).await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HumanInputCaller {
    CompletedHandoff,
    LocalProcess,
    ServerToken,
}

fn human_input_caller(
    config: &crate::config::Config,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<HumanInputCaller> {
    if from_server(config, headers) {
        return Some(HumanInputCaller::ServerToken);
    }
    if !peer?.ip().to_canonical().is_loopback() {
        return None;
    }
    if headers.contains_key(axum::http::header::FORWARDED)
        || headers.contains_key("x-forwarded-for")
    {
        return None;
    }
    let header = |name: &str| headers.get(name).map(|value| value.to_str().unwrap_or(""));
    if header("sec-fetch-site").is_some_and(|site| {
        !site.eq_ignore_ascii_case("same-origin") && !site.eq_ignore_ascii_case("none")
    }) {
        return None;
    }
    if header(axum::http::header::ORIGIN.as_str()).is_some_and(|origin| {
        !crate::utils::loopback_url::is_loopback_url(origin, Some(config.server.port))
    }) {
        return None;
    }
    Some(HumanInputCaller::LocalProcess)
}

pub(crate) struct InputResultCaller;

impl FromRequestParts<AppState> for InputResultCaller {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let headers = &parts.headers;
        if server_token(&state.config).is_some() || !is_forwarded_request(headers) {
            HumanInputCaller::from_request_parts(parts, state).await?;
            return Ok(Self);
        }
        let unique = |name| headers.get_all(name).iter().count() == 1;
        if let Some(peer) = peer_addr(&parts.extensions)
            && parts.method == axum::http::Method::GET
            && unique("x-agentdesk-forwarded-by")
            && unique("x-agentdesk-session-owner")
            && direct_request_headers(headers)
            && tailnet_peer::from_registered_node(state.into(), peer, headers).await
        {
            return Ok(Self);
        }
        Err(caller_not_allowed())
    }
}

impl FromRequestParts<AppState> for HumanInputCaller {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if parts.extensions.get::<DeviceUser>().is_some() {
            return Err(caller_not_allowed());
        }
        let peer = peer_addr(&parts.extensions);
        human_input_caller(&state.config, &parts.headers, peer)
            .ok_or_else(|| refuse_human_input_caller(&parts.headers, peer))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HumanSender {
    Local(HumanInputCaller),
    Device(u64),
}

impl From<HumanInputCaller> for HumanSender {
    fn from(caller: HumanInputCaller) -> Self {
        Self::Local(caller)
    }
}

impl FromRequestParts<AppState> for HumanSender {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if let Some(&device) = parts.extensions.get::<DeviceUser>() {
            let dashboard =
                DashboardState::new(state.pg_pool.clone(), state.config.discord.owner_id);
            let Some(signed_in) = device_user(&dashboard, device)
                .await
                .map_err(IntoResponse::into_response)?
            else {
                return Err(caller_not_allowed());
            };
            let Ok(discord_user_id) = signed_in.user.discord_user_id.parse::<u64>() else {
                return Err(caller_not_allowed());
            };
            return Ok(Self::Device(discord_user_id));
        }
        HumanInputCaller::from_request_parts(parts, state)
            .await
            .map(Self::Local)
    }
}

fn refuse_human_input_caller(headers: &HeaderMap, peer: Option<SocketAddr>) -> Response {
    tracing::warn!(
        peer_ip = peer.map(|peer| peer.ip().to_string()).as_deref(),
        has_origin = headers.contains_key(axum::http::header::ORIGIN),
        has_fetch_site = headers.contains_key("sec-fetch-site"),
        has_forwarded = headers.contains_key(axum::http::header::FORWARDED)
            || headers.contains_key("x-forwarded-for"),
        "human input: caller is neither a local process nor a server token holder"
    );
    caller_not_allowed()
}

#[cfg(test)]
pub(crate) fn loopback_peer() -> axum::extract::ConnectInfo<SocketAddr> {
    axum::extract::ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 0)))
}
