use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
};
use poise::serenity_prelude::ChannelId;
use serde::Deserialize;
use serde_json::{Value, json};

use super::AppState;
use crate::api_caller_observability::RequestPrincipal;
use crate::services::discord::health::ChannelClearError;

type Reply = (StatusCode, Json<Value>);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelClearBody {
    pub reason: String,
    pub provider: Option<String>,
}

fn refusal(status: StatusCode, error: impl Into<String>) -> Reply {
    (status, Json(json!({ "error": error.into() })))
}

pub async fn clear_channel(
    State(state): State<AppState>,
    Path(channel_id): Path<String>,
    principal: Option<Extension<RequestPrincipal>>,
    body: Result<Json<ChannelClearBody>, JsonRejection>,
) -> Reply {
    let channel_id = match channel_id.trim().parse::<u64>() {
        Ok(id) if id != 0 => ChannelId::new(id),
        _ => return refusal(StatusCode::BAD_REQUEST, "invalid channel_id"),
    };
    let body = match body {
        Ok(Json(body)) => body,
        Err(rejection) => {
            return refusal(
                StatusCode::BAD_REQUEST,
                format!("invalid body: {rejection}"),
            );
        }
    };
    let reason = body.reason.trim().to_string();
    if reason.is_empty() {
        return refusal(StatusCode::BAD_REQUEST, "reason is required");
    }
    let Some(registry) = state.health_registry.as_ref() else {
        return refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "health registry unavailable in this runtime",
        );
    };
    let caller = principal
        .and_then(|Extension(principal)| principal.claimed_agent_id)
        .unwrap_or_else(|| "anonymous".into());
    let actor = format!("api:{caller}");
    let outcome = registry
        .clear_channel(channel_id, body.provider.as_deref(), &actor, reason)
        .await;
    match outcome {
        Ok(outcome) => {
            let status = match (outcome.refused, outcome.cleared) {
                (true, _) => StatusCode::CONFLICT,
                (false, false) => StatusCode::INTERNAL_SERVER_ERROR,
                (false, true) => StatusCode::OK,
            };
            let mut body = serde_json::to_value(&outcome).unwrap_or_else(|_| json!({}));
            body["channel_id"] = json!(channel_id.get().to_string());
            (status, Json(body))
        }
        Err(ChannelClearError::ProviderUnknown) => refusal(
            StatusCode::BAD_REQUEST,
            "channel has no provider binding; name one with provider",
        ),
        Err(ChannelClearError::Runtime(error)) => refusal(StatusCode::SERVICE_UNAVAILABLE, error),
    }
}
