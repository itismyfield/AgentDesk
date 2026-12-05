use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use std::net::SocketAddr;

use super::{AppState, legacy_health_error, parse_status_code};
use crate::api_caller_observability::{AuthStrength, RequestPrincipal};
use crate::error::{AppError, ErrorCode};
use crate::services::discord::announce_audit::AnnounceActor;

pub(super) fn discord_control_endpoints_allowed(
    config: &crate::config::Config,
    peer_addr: Option<SocketAddr>,
    headers: &HeaderMap,
) -> bool {
    discord_control_auth_strength(peer_addr, || bearer_token_matches(config, headers)).is_some()
}

fn bearer_token_matches(config: &crate::config::Config, headers: &HeaderMap) -> bool {
    let Some(expected_token) = config.server.auth_token.as_deref() else {
        return false;
    };
    if expected_token.is_empty() {
        return false;
    }

    super::super::auth::extract_bearer(headers).is_some_and(|supplied| {
        crate::utils::auth::constant_time_token_eq(expected_token, supplied)
    })
}

fn discord_control_auth_strength(
    peer: Option<SocketAddr>,
    server_admin: impl FnOnce() -> bool,
) -> Option<AuthStrength> {
    if server_admin() {
        Some(AuthStrength::ServerAdmin)
    } else if peer.is_some_and(|addr| addr.ip().is_loopback()) {
        Some(AuthStrength::Loopback)
    } else {
        None
    }
}

/// POST /api/discord/send-to-agent — role_id-based agent routing.
///
/// Auth and `ConnectInfo` requirements as for `send_handler`.
pub async fn send_to_agent_handler(
    State(state): State<AppState>,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
    principal: Option<axum::Extension<RequestPrincipal>>,
    body: Bytes,
) -> Response {
    let Some(auth_strength) = discord_control_auth_strength(Some(peer_addr), || {
        principal.is_some_and(|p| p.auth_strength == AuthStrength::ServerAdmin)
    }) else {
        return legacy_health_error(AppError::new(
            StatusCode::FORBIDDEN,
            ErrorCode::Policy,
            "auth_token required for non-loopback host",
        ))
        .into_response();
    };

    let Some(registry) = state.health_registry.as_deref() else {
        return legacy_health_error(AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Config,
            "Discord not available (standalone mode)",
        ))
        .into_response();
    };

    let body_str = String::from_utf8_lossy(&body);
    let (status_str, response_body) =
        crate::services::discord::outbound::send_to_agent::handle_send_to_agent(
            registry,
            state.pg_pool_ref(),
            &body_str,
            AnnounceActor::from(auth_strength),
        )
        .await;
    let status = parse_status_code(status_str);
    let json: serde_json::Value =
        serde_json::from_str(&response_body).unwrap_or(serde_json::json!({"error": "internal"}));
    (status, Json(json)).into_response()
}
