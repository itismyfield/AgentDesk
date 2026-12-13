use axum::{Json, extract::State, http::StatusCode};
use serde::Deserialize;
use serde_json::json;

use super::pg_required_response;
use crate::api_caller_observability::{AuthStrength, RequestPrincipal};
use crate::domain::outbound::key::ManualOutboundDeliveryId;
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
    /// Reply expectation appended to the handoff body. `Some(true)` requires a reply,
    /// `Some(false)` marks a reply as unnecessary, and omission adds no expectation.
    #[serde(default)]
    pub expect_reply: Option<bool>,
    pub correlation_id: Option<String>,
    pub semantic_event_id: Option<String>,
}

/// POST /api/agents/:id/message
/// Send a trigger-capable agent-to-agent handoff through the announce bot.
pub async fn agent_message(
    State(state): State<super::AppState>,
    axum::extract::Path(to_agent_id): axum::extract::Path<String>,
    principal: Option<axum::Extension<RequestPrincipal>>,
    axum::Json(body): axum::Json<AgentMessageBody>,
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

    let channel_kind = match crate::domain::agent_handoff::AgentHandoffChannelKind::parse(
        body.channel_kind.as_deref(),
    ) {
        Ok(channel_kind) => channel_kind,
        Err(error) => return bad_request(error),
    };

    let delivery_id = body
        .correlation_id
        .as_deref()
        .zip(body.semantic_event_id.as_deref())
        .filter(|(correlation_id, semantic_event_id)| {
            !correlation_id.trim().is_empty() && !semantic_event_id.trim().is_empty()
        })
        .map(
            |(correlation_id, semantic_event_id)| ManualOutboundDeliveryId {
                correlation_id,
                semantic_event_id,
            },
        );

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
            delivery_id,
        },
        AnnounceActor::from(principal.map_or(AuthStrength::None, |p| p.0.auth_strength)),
    )
    .await
    {
        Ok(response) => (StatusCode::OK, Json(response.to_value())),
        Err(error) => (error.status(), Json(error.body())),
    }
}
