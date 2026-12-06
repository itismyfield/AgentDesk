use axum::{
    Extension, Json,
    extract::{ConnectInfo, Path, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::json;
use std::net::SocketAddr;

use super::{AppState, pg_required_response};
use crate::api_caller_observability::{AuthStrength, RequestPrincipal};
use crate::domain::agent_handoff::AgentHandoffChannelKind;
use crate::services::discord::agent_handoff::{AgentAnnounceRequest, send_agent_handoff};
use crate::services::discord::announce_audit::AnnounceActor;
use crate::utils::api::bad_request;

#[derive(Debug, Deserialize)]
pub struct AgentMessageBody {
    pub from_agent_id: String,
    pub message: String,
    #[serde(default)]
    pub channel_kind: Option<String>,
    #[serde(default)]
    pub prefix: Option<bool>,
    /// Reply-expectation contract appended to the handoff body. `Some(true)` →
    /// 회신 필수, `Some(false)` → 회신 불필요, omitted → no contract (default).
    #[serde(default)]
    pub expect_reply: Option<bool>,
}

/// POST /api/agents/{id}/message — post a handoff through the announce bot.
pub async fn agent_message(
    State(state): State<AppState>,
    Path(to_agent_id): Path<String>,
    principal: Option<Extension<RequestPrincipal>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(body): Json<AgentMessageBody>,
) -> (StatusCode, Json<serde_json::Value>) {
    let Some(pool) = state.pg_pool_ref() else {
        return pg_required_response();
    };
    let Some(registry) = state.health_registry.as_ref() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "Discord not available (standalone mode)"})),
        );
    };

    let channel_kind = match AgentHandoffChannelKind::parse(body.channel_kind.as_deref()) {
        Ok(channel_kind) => channel_kind,
        Err(error) => return bad_request(error),
    };
    let strength = principal.map_or(AuthStrength::None, |p| p.0.auth_strength);
    let actor = match strength {
        AuthStrength::None
            if peer.is_some_and(|Extension(ConnectInfo(addr))| addr.ip().is_loopback()) =>
        {
            AnnounceActor::Loopback
        }
        strength => AnnounceActor::from(strength),
    };
    match send_agent_handoff(
        registry,
        pool,
        AgentAnnounceRequest {
            from_agent_id: &body.from_agent_id,
            to_agent_id: &to_agent_id,
            message: &body.message,
            channel_kind,
            prefix: body.prefix.unwrap_or(true),
            expect_reply: body.expect_reply,
        },
        actor,
    )
    .await
    {
        Ok(response) => (StatusCode::OK, Json(response.to_value())),
        Err(error) => (error.status(), Json(error.body())),
    }
}
