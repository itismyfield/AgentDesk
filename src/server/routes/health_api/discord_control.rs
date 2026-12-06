use axum::{
    Extension, Json,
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
    if peer_addr.is_some_and(|addr| addr.ip().is_loopback()) {
        return true;
    }
    let Some(expected) = config
        .server
        .auth_token
        .as_deref()
        .filter(|token| !token.is_empty())
    else {
        return false;
    };
    super::super::auth::extract_bearer(headers)
        .is_some_and(|supplied| crate::utils::auth::constant_time_token_eq(expected, supplied))
}

/// POST /api/discord/send-to-agent — role_id-based agent routing.
pub async fn send_to_agent_handler(
    State(state): State<AppState>,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
    principal: Option<Extension<RequestPrincipal>>,
    body: Bytes,
) -> Response {
    let actor = if principal.is_some_and(|p| p.0.auth_strength == AuthStrength::ServerAdmin) {
        AnnounceActor::ServerAdmin
    } else if peer_addr.ip().is_loopback() {
        AnnounceActor::Loopback
    } else {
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

    let body = String::from_utf8_lossy(&body);
    let (status_str, response_body) =
        crate::services::discord::outbound::send_to_agent::handle_send_to_agent(
            registry,
            state.pg_pool_ref(),
            &body,
            actor,
        )
        .await;
    let status = parse_status_code(status_str);
    let json: serde_json::Value =
        serde_json::from_str(&response_body).unwrap_or(serde_json::json!({"error": "internal"}));
    (status, Json(json)).into_response()
}
