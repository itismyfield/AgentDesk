use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::json;

use super::AppState;
#[cfg(unix)]
use super::auth::tailnet_peer::from_registered_node;
use super::respond::{self, Reply, error as refusal};
use crate::api_caller_observability::RequestPrincipal;
use crate::services::discord::commands::channel_settings::{ChannelSetting, SettingOutcome};
use crate::services::discord::health::ChannelClearError;
use poise::serenity_prelude::ChannelId;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelClearBody {
    pub reason: String,
    pub provider: Option<String>,
    #[cfg(unix)]
    pub idle_family: Option<Vec<u64>>,
}

pub async fn clear_channel(
    State(state): State<AppState>,
    Path(channel_id): Path<String>,
    principal: Option<Extension<RequestPrincipal>>,
    #[cfg(unix)] headers: axum::http::HeaderMap,
    #[cfg(unix)] peer: Option<Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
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
    let actor = format!("api:{caller}");
    #[cfg(unix)]
    if let Some(ids) = body.idle_family {
        use crate::services::{
            discord::commands::node::movement::family, session_forwarding, tui_o::cutover,
        };
        use adk_discord::services::discord::shared_state::IdleClear;
        let Some(Extension(axum::extract::ConnectInfo(peer))) = peer else {
            return unavailable();
        };
        let local = state.cluster_instance_id.as_deref();
        if !from_registered_node((&state).into(), peer, &headers).await
            || session_forwarding::enforce_receiver_fence(&headers, local, local).is_err()
            || ids.first() != Some(&channel_id.get())
        {
            return refusal(StatusCode::CONFLICT, "unverified idle clear");
        }
        let runtime = registry.channel_runtime(channel_id, body.provider.as_deref());
        let Ok((http, shared)) = runtime.await else {
            return unavailable();
        };
        let gate = shared.dispatch.admission_gate(channel_id.get());
        let Ok(_gate) = gate.try_write_owned() else {
            return unavailable();
        };
        for &child in &ids[1..] {
            if cutover::record_thread_child_by_id(child, channel_id.get())
                .await
                .is_err()
            {
                return refusal(StatusCode::CONFLICT, "unverified idle clear");
            }
        }
        if family(channel_id.get()).ok().as_ref() != Some(&ids) {
            return refusal(StatusCode::CONFLICT, "unverified idle clear");
        }
        let result = IdleClear(&http, &shared).run(&ids, &actor).await;
        return (StatusCode::OK, Json(json!(result)));
    }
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
