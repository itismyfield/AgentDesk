use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::json;

use super::AppState;
use super::auth::tailnet_peer::from_registered_node;
use super::respond::{self, Reply, error as refusal, registry_unavailable as unavailable};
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
) -> Reply {
    let (channel_id, body) = match channel_request(&channel_id, body) {
        Ok(request) => request,
        Err(reply) => return reply,
    };
    let reason = body.reason.trim().to_string();
    if reason.is_empty() {
        return refusal(StatusCode::BAD_REQUEST, "reason is required");
    }
    let Some(registry) = state.health_registry.as_ref() else {
        return unavailable();
    };
    let caller = principal
        .and_then(|Extension(principal)| principal.claimed_agent_id)
        .unwrap_or_else(|| "anonymous".into());
    let local = state.cluster_instance_id.as_deref();
    if body.idle_family.is_some() || body.discord_actor.is_some() {
        use crate::services::session_forwarding;
        let Some(Extension(axum::extract::ConnectInfo(peer))) = peer else {
            return unavailable();
        };
        if !from_registered_node((&state).into(), peer, &headers).await
            || session_forwarding::enforce_receiver_fence(&headers, local, local).is_err()
        {
            return refusal(StatusCode::CONFLICT, "unverified forwarded clear");
        }
    }
    let actor = format!("api:{caller}");
    let provider = body.provider.as_deref();
    if let Some(ids) = body.idle_family {
        use crate::services::chat::actions::node::movement::verify_family;
        use crate::services::turn_orchestrator::native_settlement::IdleBlock;
        use adk_chat::services::chat::outbound::ports::IdleClear;
        if ids.first() != Some(&channel_id.get()) || body.discord_actor.is_some() {
            return refusal(StatusCode::CONFLICT, "unverified idle clear");
        }
        let runtime = registry.channel_runtime(channel_id, provider);
        let Ok((http, shared)) = runtime.await else {
            return unavailable();
        };
        let gate = shared.dispatch.admission_gate(channel_id.get());
        let (Ok(_gate), Some(local)) = (gate.try_write_owned(), local) else {
            return unavailable();
        };
        let runtime = IdleClear(&http, &shared);
        let targets = match verify_family(runtime, &ids, local).await {
            Ok(targets) => targets,
            Err(error) => {
                let (status, mut body) = refusal(StatusCode::CONFLICT, "unverified idle clear");
                if let Some(at) = error.downcast_ref::<IdleBlock>() {
                    body.0["channel"] = json!(at.channel);
                    body.0["reason"] = json!(at.reason);
                }
                return (status, body);
            }
        };
        let result = targets.run(runtime, &actor).await;
        return (StatusCode::OK, Json(json!(result)));
    }
    let (actor, forwarded) = match (body.discord_actor, reason.as_str()) {
        (Some(user), "!clear") => (user.to_string(), Some("!clear")),
        (Some(user), "/clear") => (user.to_string(), Some("/clear")),
        (Some(_), _) => return refusal(StatusCode::BAD_REQUEST, "invalid clear command"),
        (None, _) => (actor, None),
    };
    let outcome = registry
        .clear_channel(channel_id, provider, &actor, reason, forwarded)
        .await;
    let unknown = "channel has no provider binding; name one with provider";
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(error) => return channel_error(error, unknown),
    };
    let status = match (outcome.refused, outcome.cleared) {
        (true, _) => StatusCode::CONFLICT,
        (false, false) => StatusCode::INTERNAL_SERVER_ERROR,
        (false, true) => StatusCode::OK,
    };
    let mut body = serde_json::to_value(&outcome).unwrap_or_else(|_| json!({}));
    body["channel_id"] = json!(channel_id.get().to_string());
    (status, Json(body))
}

fn channel_error(error: ChannelClearError, unknown: &str) -> Reply {
    match error {
        ChannelClearError::ProviderUnknown => refusal(StatusCode::BAD_REQUEST, unknown),
        ChannelClearError::Runtime(error) => refusal(StatusCode::SERVICE_UNAVAILABLE, error),
    }
}

fn channel_request<T>(
    id: &str,
    body: Result<Json<T>, JsonRejection>,
) -> Result<(ChannelId, T), Reply> {
    let channel = respond::channel_id(id)?;
    let Json(body) = body.map_err(respond::invalid_body)?;
    Ok((channel, body))
}

pub async fn channel_settings(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Result<Json<ChannelSetting>, JsonRejection>,
) -> Result<Reply, Reply> {
    if !state.config.cluster.runtime_profile.is_full() {
        return Err(refusal(StatusCode::FORBIDDEN, "Full server required"));
    }
    let (channel, setting) = channel_request(&id, body)?;
    let registry = super::channel_registry(&state)?;
    let result = registry.channel_settings(channel, setting).await;
    let (provider, (outcome, notice)) =
        result.map_err(|error| channel_error(error, "channel has no provider binding"))?;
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
    Ok((status, Json(body)))
}
