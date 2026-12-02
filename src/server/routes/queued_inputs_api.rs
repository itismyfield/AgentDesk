//! Waiting mailbox inputs of a channel: list them, and cancel one or all the way `/cancel-queued`
//! does. The running turn and its session are never touched.

use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
};
use poise::serenity_prelude::{ChannelId, MessageId};
use serde::Deserialize;
use serde_json::{Value, json};

use super::AppState;
use crate::services::discord::health::waiting_inputs::WaitingInputsError;

type Reply = (StatusCode, Json<Value>);

#[derive(Debug, Default, Deserialize)]
pub struct WaitingInputsQuery {
    pub provider: Option<String>,
}

/// Only `message_id` and `provider`: a misspelt key is refused rather than read as a clear.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelWaitingInputsBody {
    /// One waiting input; absent cancels every waiting input, as `/cancel-queued` without an ID.
    /// An explicit `null` stays `Some(Null)` so it is refused instead of clearing everything.
    #[serde(default, deserialize_with = "present")]
    pub message_id: Option<Value>,
    pub provider: Option<String>,
}

fn present<'de, D: serde::Deserializer<'de>>(raw: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(raw).map(Some)
}

fn refusal(status: StatusCode, error: impl Into<String>) -> Reply {
    (status, Json(json!({ "error": error.into() })))
}

fn channel(raw: &str) -> Result<ChannelId, Reply> {
    match raw.trim().parse::<u64>() {
        Ok(id) if id != 0 => Ok(ChannelId::new(id)),
        _ => Err(refusal(StatusCode::BAD_REQUEST, "invalid channel_id")),
    }
}

fn registry(
    state: &AppState,
) -> Result<&std::sync::Arc<crate::services::discord::health::HealthRegistry>, Reply> {
    state.health_registry.as_ref().ok_or_else(|| {
        refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "health registry unavailable in this runtime",
        )
    })
}

fn runtime_error(error: WaitingInputsError) -> Reply {
    match error {
        WaitingInputsError::Ambiguous(providers) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "several providers hold waiting inputs for this channel; name one with provider",
                "providers": providers,
            })),
        ),
        WaitingInputsError::RuntimeConflict(provider) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "several runtimes of this provider claim the channel",
                "provider": provider,
            })),
        ),
        WaitingInputsError::Unreadable(error) => refusal(StatusCode::SERVICE_UNAVAILABLE, error),
    }
}

/// `GET /api/channels/{id}/queued-inputs`: the inputs `/cancel-queued` autocomplete offers.
pub async fn list_queued_inputs(
    State(state): State<AppState>,
    Path(channel_id): Path<String>,
    Query(query): Query<WaitingInputsQuery>,
) -> Reply {
    let (channel_id, registry) = match (channel(&channel_id), registry(&state)) {
        (Ok(channel_id), Ok(registry)) => (channel_id, registry),
        (Err(reply), _) | (_, Err(reply)) => return reply,
    };
    let provider = query.provider.as_deref();
    match registry.waiting_inputs(channel_id, provider).await {
        Ok((provider, inputs)) => (
            StatusCode::OK,
            Json(json!({
                "channel_id": channel_id.get().to_string(),
                "provider": provider,
                "count": inputs.len(),
                "inputs": inputs,
            })),
        ),
        Err(error) => runtime_error(error),
    }
}

/// `POST /api/channels/{id}/queued-inputs/cancel`: removes one waiting input by `message_id`, or
/// every waiting input when it is absent or the body is empty. Nothing removed is `not_waiting`.
pub async fn cancel_queued_inputs(
    State(state): State<AppState>,
    Path(channel_id): Path<String>,
    body: Bytes,
) -> Reply {
    // No body, or only whitespace, is the same as `{}`; a client need not send JSON to clear.
    let body: CancelWaitingInputsBody = if body.iter().all(u8::is_ascii_whitespace) {
        CancelWaitingInputsBody::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(body) => body,
            Err(error) => {
                return refusal(StatusCode::BAD_REQUEST, format!("invalid body: {error}"));
            }
        }
    };
    let (channel_id, registry) = match (channel(&channel_id), registry(&state)) {
        (Ok(channel_id), Ok(registry)) => (channel_id, registry),
        (Err(reply), _) | (_, Err(reply)) => return reply,
    };
    let target = match body.message_id {
        None => None,
        Some(raw) => {
            let id = match &raw {
                Value::String(text) => text.trim().parse::<u64>().ok(),
                other => other.as_u64(),
            };
            match id.filter(|id| *id != 0) {
                Some(id) => Some(MessageId::new(id)),
                None => return refusal(StatusCode::BAD_REQUEST, "invalid message_id"),
            }
        }
    };
    let provider = body.provider.as_deref();
    let mut owner_lookup_failed = false;
    if let (Some(pool), Some(local)) = (&state.pg_pool, state.cluster_instance_id.as_deref()) {
        let channel = channel_id.get().to_string();
        let owner =
            crate::services::session_forwarding::load_cancel_turn_session(pool, &channel).await;
        match owner {
            Ok(session) => {
                let owner = session.and_then(|session| {
                    let matches_provider = provider.is_none_or(|requested| {
                        session
                            .provider_name
                            .as_deref()
                            .is_none_or(|active| active.eq_ignore_ascii_case(requested))
                    });
                    session.owner_instance_id.filter(|_| matches_provider)
                });
                if let Some(owner) = owner
                    .as_deref()
                    .map(str::trim)
                    .filter(|owner| !owner.is_empty() && *owner != local.trim())
                {
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({
                            "error": "cancel waiting inputs on the node owning the channel's active turn",
                            "owner_instance_id": owner,
                        })),
                    );
                }
            }
            Err(error) => {
                tracing::warn!(%channel_id, %error, "queued-input cancel owner lookup failed");
                owner_lookup_failed = true;
            }
        }
    }
    match registry
        .cancel_waiting_inputs(channel_id, provider, target)
        .await
    {
        Ok(report) => {
            if owner_lookup_failed && report.outcome == "not_waiting" {
                return refusal(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "channel owner lookup unavailable",
                );
            }
            let status = match report.error {
                Some(_) => StatusCode::INTERNAL_SERVER_ERROR,
                None => StatusCode::OK,
            };
            let mut body = serde_json::to_value(&report).unwrap_or_else(|_| json!({}));
            body["channel_id"] = json!(channel_id.get().to_string());
            (status, Json(body))
        }
        Err(error) => runtime_error(error),
    }
}
