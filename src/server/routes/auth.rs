use axum::{Json, extract::State, response::IntoResponse};
use serde_json::json;
use std::net::SocketAddr;

use super::AppState;
use crate::api_caller_observability::{AuthStrength, RequestPrincipal};

mod tailnet_peer;
pub(super) use tailnet_peer::is_tailnet_peer;

pub(in crate::server) fn is_cluster_setup_path(path: &str) -> bool {
    let path = path
        .strip_prefix("/api")
        .filter(|rest| rest.starts_with('/'))
        .unwrap_or(path);
    path == "/cluster/join-instructions"
        || path
            .strip_prefix("/cluster/nodes/")
            .and_then(|rest| rest.split_once('/'))
            .is_some_and(|(id, action)| !id.is_empty() && action == "probe")
}

#[derive(Clone, Copy)]
pub(in crate::server) struct GuardedClusterSetup;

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

/// GET /api/auth/session
/// Public authentication probe; never treats reaching this handler as proof.
pub async fn get_session(
    State(state): State<AppState>,
    req: axum::extract::Request,
) -> impl IntoResponse {
    let auth_enabled = state
        .config
        .server
        .auth_token
        .as_deref()
        .is_some_and(|s| !s.is_empty());
    let authenticated =
        dashboard_auth_strength(&state.config, req.headers(), peer_addr_from_request(&req))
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

pub(crate) async fn issue_ws_ticket(
    axum::Extension(access): axum::Extension<crate::server::dashboard_auth::DashboardAccess>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    match access.issue(&headers) {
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

/// Internal / in-process webhook paths that are invoked by this same dcserver
/// over the loopback interface (policy engine, internal_api client).
///
/// Issue #2047 — Finding 1 & 2:
/// These paths must NOT be exposed to the LAN. Previously the middleware did
/// a blanket `path.starts_with("/internal/") || path.starts_with("/hook/")`
/// bypass which made every protected handler under those prefixes callable
/// without any Bearer / loopback proof. We now require either:
///   - the peer address is loopback (127.0.0.1 / ::1), OR
///   - a valid `Authorization: Bearer <auth_token>` is presented.
///
/// Same-origin (Origin/Referer) bypass is intentionally NOT honoured for these
/// paths because headers are trivially forgeable by a LAN attacker.
fn is_internal_loopback_path(path: &str) -> bool {
    path.starts_with("/hook/")
        || path.starts_with("/hooks/")
        || path.starts_with("/tui/")
        || path == "/dispatched-sessions/webhook"
        || path.starts_with("/internal/")
}

pub(in crate::server) fn extract_bearer(headers: &axum::http::HeaderMap) -> Option<&str> {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
}

fn peer_addr_from_request(req: &axum::extract::Request) -> Option<SocketAddr> {
    req.extensions()
        .get::<axum::extract::ConnectInfo<SocketAddr>>()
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
        && !headers.keys().any(|name| {
            let key = name.as_str();
            matches!(
                key,
                "authorization"
                    | "origin"
                    | "referer"
                    | "forwarded"
                    | "via"
                    | "x-real-ip"
                    | "x-agentdesk-forwarded-by"
            ) || key.starts_with("x-forwarded-")
                || key.starts_with("sec-fetch-")
                || key.starts_with("tailscale-")
        })
}

fn dashboard_auth_strength(
    config: &crate::config::Config,
    headers: &axum::http::HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<AuthStrength> {
    let Some(expected) = config
        .server
        .auth_token
        .as_deref()
        .filter(|s| !s.is_empty())
    else {
        return Some(AuthStrength::None);
    };
    if extract_bearer(headers)
        .is_some_and(|token| crate::utils::auth::constant_time_token_eq(expected, token))
    {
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

fn unauthorized_response() -> axum::response::Response {
    axum::response::Response::builder()
        .status(401)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            r#"{"error":"unauthorized","message":"Bearer token required"}"#,
        ))
        .unwrap_or_default()
}

async fn run_with_request_principal(
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
    auth_strength: AuthStrength,
) -> axum::response::Response {
    let principal = RequestPrincipal::from_headers(req.headers(), auth_strength);
    req.extensions_mut().insert(principal);
    next.run(req).await
}

/// Internal routes require socket or configured Bearer proof; only node-to-node
/// routes accept tokenless tailnet peers. Other routes keep the configured auth mode.
pub async fn auth_middleware(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    // Note: path is relative to the /api nest, so "/health" not "/api/health"
    let path = req.uri().path();
    let headers = req.headers().clone();
    let peer = peer_addr_from_request(&req);

    let ingest = req.method() == axum::http::Method::POST && path == "/rate-limits/ingest";
    if is_internal_loopback_path(path) || ingest {
        if is_loopback_peer(peer) && (!ingest || direct_collector_metadata(&req)) {
            return run_with_request_principal(req, next, AuthStrength::Loopback).await;
        }
        if let Some(expected_token) = state.config.server.auth_token.as_deref() {
            if !expected_token.is_empty() {
                if let Some(token) = extract_bearer(&headers) {
                    if crate::utils::auth::constant_time_token_eq(expected_token, token) {
                        return run_with_request_principal(req, next, AuthStrength::ServerAdmin)
                            .await;
                    }
                }
            }
        }
        if state
            .config
            .server
            .auth_token
            .as_deref()
            .is_none_or(str::is_empty)
            && tailnet_peer::allows(&req, peer)
        {
            tracing::debug!(method = %req.method(), route = path, auth_strength = "TailnetPeer",
                "node request authenticated");
            return run_with_request_principal(req, next, AuthStrength::TailnetPeer).await;
        }
        return unauthorized_response();
    }

    if path == "/health" || path == "/auth/session" {
        return run_with_request_principal(req, next, AuthStrength::None).await;
    }
    let Some(strength) = dashboard_auth_strength(&state.config, &headers, peer) else {
        return unauthorized_response();
    };
    if is_cluster_setup_path(path)
        && strength != AuthStrength::ServerAdmin
        && req.extensions().get::<GuardedClusterSetup>().is_none()
    {
        return (
            axum::http::StatusCode::FORBIDDEN,
            Json(json!({"error":"forbidden","code":"cluster_setup_not_allowed"})),
        )
            .into_response();
    }
    run_with_request_principal(req, next, strength).await
}

/// Who may speak for a human on the human-input route: a non-browser process on this host,
/// or a holder of the server token. A body author is honored only behind one of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HumanInputCaller {
    LocalProcess,
    ServerToken,
}

impl HumanInputCaller {
    pub(super) fn auth_strength(self) -> AuthStrength {
        match self {
            Self::ServerToken => AuthStrength::ServerAdmin,
            Self::LocalProcess => AuthStrength::None,
        }
    }
}

fn human_input_caller(
    config: &crate::config::Config,
    headers: &axum::http::HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<HumanInputCaller> {
    let token = config
        .server
        .auth_token
        .as_deref()
        .filter(|token| !token.is_empty());
    if let (Some(expected), Some(supplied)) = (token, extract_bearer(headers))
        && crate::utils::auth::constant_time_token_eq(expected, supplied)
    {
        return Some(HumanInputCaller::ServerToken);
    }
    if !peer?.ip().to_canonical().is_loopback() {
        return None;
    }
    // A same-host proxy (e.g. Tailscale serve) arrives as loopback; its forwarded headers say so.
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
    // Browsers send Origin on every POST, so a foreign page or a rebinding name shows up here.
    if header(axum::http::header::ORIGIN.as_str()).is_some_and(|origin| {
        !crate::utils::loopback_url::is_loopback_url(origin, Some(config.server.port))
    }) {
        return None;
    }
    Some(HumanInputCaller::LocalProcess)
}

impl axum::extract::FromRequestParts<AppState> for HumanInputCaller {
    type Rejection = axum::response::Response;

    /// Runs before the body extractor, so a refused caller's body is never read.
    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<axum::extract::ConnectInfo<SocketAddr>>()
            .map(|info| info.0);
        human_input_caller(&state.config, &parts.headers, peer)
            .ok_or_else(|| refuse_human_input_caller(&parts.headers, peer))
    }
}

fn refuse_human_input_caller(
    headers: &axum::http::HeaderMap,
    peer: Option<SocketAddr>,
) -> axum::response::Response {
    tracing::warn!(
        peer_ip = peer.map(|peer| peer.ip().to_string()).as_deref(),
        has_origin = headers.contains_key(axum::http::header::ORIGIN),
        has_fetch_site = headers.contains_key("sec-fetch-site"),
        has_forwarded = headers.contains_key(axum::http::header::FORWARDED)
            || headers.contains_key("x-forwarded-for"),
        "human input: caller is neither a local process nor a server token holder"
    );
    (
        axum::http::StatusCode::FORBIDDEN,
        Json(json!({"ok": false, "error": "caller_not_allowed"})),
    )
        .into_response()
}

/// Loopback socket peer for tests that drive the HTTP routes in-process.
#[cfg(test)]
pub(crate) fn loopback_peer() -> axum::extract::ConnectInfo<SocketAddr> {
    axum::extract::ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 0)))
}
