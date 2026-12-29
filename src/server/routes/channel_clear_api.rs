use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;

use super::AppState;
use super::auth::tailnet_peer::from_registered_node;
use super::respond::{self, Reply, error as refusal};
use crate::api_caller_observability::RequestPrincipal;
use crate::domain::ids::{ChannelId, UserId};
use crate::services::chat::actions::channel_settings::{ChannelSetting, SettingOutcome};
use crate::services::chat::status::ChannelClearError;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelClearBody {
    pub reason: String,
    pub provider: Option<String>,
    pub idle_family: Option<Vec<u64>>,
    pub discord_actor: Option<UserId>,
}

pub async fn clear_channel(
    State(state): State<AppState>,
    Path(channel_id): Path<String>,
    principal: Option<Extension<RequestPrincipal>>,
    headers: axum::http::HeaderMap,
    peer: Option<Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    body: Result<Json<ChannelClearBody>, JsonRejection>,
) -> Result<Response, Reply> {
    let (channel_id, body) = channel_request(&channel_id, body)?;
    let reason = body.reason.trim().to_string();
    if reason.is_empty() {
        return Err(refusal(StatusCode::BAD_REQUEST, "reason is required"));
    }
    let registry = state.health_registry.as_ref().ok_or_else(unavailable)?;
    let caller = principal
        .and_then(|Extension(principal)| principal.claimed_agent_id)
        .unwrap_or_else(|| "anonymous".into());
    let local = state.cluster_instance_id.as_deref();
    if body.idle_family.is_some() || body.discord_actor.is_some() {
        use crate::services::session_forwarding;
        let Some(Extension(axum::extract::ConnectInfo(peer))) = peer else {
            return Err(unavailable());
        };
        if !from_registered_node((&state).into(), peer, &headers).await
            || session_forwarding::enforce_receiver_fence(&headers, local, local).is_err()
        {
            return Err(refusal(StatusCode::CONFLICT, "unverified forwarded clear"));
        }
    }
    let actor = format!("api:{caller}");
    let provider = body.provider.as_deref();
    if let Some(ids) = body.idle_family {
        use crate::services::chat::actions::node::movement::{NODE_DELIVERIES, verify_family};
        use crate::services::turn_orchestrator::native_settlement::{IdleBlock, IdleFailure};
        use adk_chat::services::chat::outbound::ports::IdleClear;
        if ids.first() != Some(&channel_id.get()) || body.discord_actor.is_some() {
            return Err(refusal(StatusCode::CONFLICT, "unverified idle clear"));
        }
        let runtime = registry.channel_runtime(channel_id, provider);
        let (http, shared) = runtime.await.map_err(|_| unavailable())?;
        let local = local.ok_or_else(unavailable)?;
        let runtime = IdleClear(&http, &shared);
        let targets = verify_family(runtime, &ids, local)
            .await
            .map_err(|error| match error.downcast::<IdleBlock>() {
                Ok(at) => (StatusCode::CONFLICT, Json(json!(at))),
                Err(_) => refusal(StatusCode::CONFLICT, "unverified idle clear"),
            })?;
        let operation = headers
            .get("x-agentdesk-node-operation")
            .and_then(|s| s.to_str().ok()?.parse().ok());
        let deliveries = targets.delivery_header();
        let result = targets
            .forwarded(runtime, &actor, operation)
            .await
            .map_err(|e| IdleFailure::Blocked(e.at(channel_id.get())));
        let mut reply = Json(json!(result)).into_response();
        if result.is_ok() {
            reply.headers_mut().insert(
                NODE_DELIVERIES,
                deliveries.parse().map_err(|_| unavailable())?,
            );
        }
        return Ok(reply);
    }
    let (actor, forwarded) = match (body.discord_actor, reason.as_str()) {
        (Some(user), "!clear") => (user.to_string(), Some("!clear")),
        (Some(user), "/clear") => (user.to_string(), Some("/clear")),
        (Some(_), _) => return Err(refusal(StatusCode::BAD_REQUEST, "invalid clear command")),
        (None, _) => (actor, None),
    };
    let outcome = registry
        .clear_channel(channel_id, provider, &actor, reason, forwarded)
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
            Ok((status, Json(body)).into_response())
        }
        Err(ChannelClearError::ProviderUnknown) => Err(refusal(
            StatusCode::BAD_REQUEST,
            "channel has no provider binding; name one with provider",
        )),
        Err(ChannelClearError::Runtime(error)) => {
            Err(refusal(StatusCode::SERVICE_UNAVAILABLE, error))
        }
    }
}

fn channel_request<T>(
    id: &str,
    body: Result<Json<T>, JsonRejection>,
) -> Result<(ChannelId, T), Reply> {
    let channel = respond::channel_id(id)?;
    let Json(body) =
        body.map_err(|error| refusal(StatusCode::BAD_REQUEST, format!("invalid body: {error}")))?;
    Ok((channel, body))
}

fn unavailable() -> Reply {
    refusal(
        StatusCode::SERVICE_UNAVAILABLE,
        "health registry unavailable in this runtime",
    )
}

pub async fn channel_settings(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Result<Json<ChannelSetting>, JsonRejection>,
) -> Reply {
    if !state.config.cluster.runtime_profile.is_full() {
        return refusal(StatusCode::FORBIDDEN, "Full server required");
    }
    let (channel, setting) = match channel_request(&id, body) {
        Ok(request) => request,
        Err(reply) => return reply,
    };
    let Some(registry) = state.health_registry.as_ref() else {
        return unavailable();
    };
    let (provider, (outcome, notice)) = match registry.channel_settings(channel, setting).await {
        Ok(result) => result,
        Err(ChannelClearError::ProviderUnknown) => {
            return refusal(StatusCode::BAD_REQUEST, "channel has no provider binding");
        }
        Err(ChannelClearError::Runtime(error)) => {
            return refusal(StatusCode::SERVICE_UNAVAILABLE, error);
        }
    };
    let status = match outcome {
        SettingOutcome::Refused => StatusCode::CONFLICT,
        SettingOutcome::Failed => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::OK,
    };
    let mut body = json!({"channel_id":channel.to_string(), "provider":provider.as_str(),
                          "outcome":outcome, "notice":notice});
    if !status.is_success() {
        body["error"] = notice.into();
    }
    (status, Json(body))
}
