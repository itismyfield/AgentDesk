use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

use super::AppState;
use super::auth::tailnet_peer::from_registered_node;
use super::respond::{self, Reply, error as refusal, registry_unavailable as unavailable};
use crate::api_caller_observability::RequestPrincipal;
use crate::domain::ids::ChannelId;
use crate::services::chat::actions::channel_settings::{ChannelSetting, SettingOutcome};
use crate::services::chat::status::ChannelClearError;

use crate::services::chat::actions::channel_control::{
    ChannelClearBody, NODE_DELIVERIES, Reply as ControlReply, receiver::receive,
};

pub async fn clear_channel(
    State(state): State<AppState>,
    Path(channel_id): Path<String>,
    principal: Option<Extension<RequestPrincipal>>,
    device: Option<Extension<super::request_actor::DeviceUser>>,
    headers: axum::http::HeaderMap,
    peer: Option<Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    body: Result<Json<ChannelClearBody>, JsonRejection>,
) -> Result<Response, Reply> {
    use crate::db::session_transcripts::{at_clear_request, clear_request_floor};
    let mut floor = clear_request_floor();
    let (channel_id, body) = channel_request(&channel_id, body)?;
    if body.reason.trim().is_empty() {
        return Err(refusal(StatusCode::BAD_REQUEST, "reason is required"));
    }
    if device.is_some()
        && (body.cancel.is_some() || body.idle_family.is_some() || body.discord_actor.is_some())
    {
        return Err(refusal(StatusCode::CONFLICT, "unverified forwarded clear"));
    }
    let registry = super::channel_registry(&state)?;
    let actor = match device {
        Some(_) => "api:phone".into(),
        None => api_actor(principal),
    };
    let local = state.cluster_instance_id.as_deref();
    if body.idle_family.is_some() || body.discord_actor.is_some() {
        use crate::services::session_forwarding;
        let Some(Extension(axum::extract::ConnectInfo(peer))) = peer else {
            return Err(unavailable());
        };
        if !from_registered_node((&state).into(), peer, &headers).await
            || session_forwarding::enforce_receiver_fence(&headers, local, local).is_err()
        {
            tracing::warn!(%channel_id, reason="unverified forwarded clear", "clear refused");
            return Err(refusal(StatusCode::CONFLICT, "unverified forwarded clear"));
        }
        if body.discord_actor.is_some()
            && let Some(id) = headers
                .get(crate::services::chat::actions::channel_control::CLEAR_EVENT)
                .and_then(|value| value.to_str().ok()?.parse::<u64>().ok())
                .filter(|id| *id != 0)
        {
            floor = id;
        }
    }
    let operation = headers
        .get("x-agentdesk-node-operation")
        .and_then(|s| s.to_str().ok()?.parse().ok());
    let ControlReply(status, body, deliveries) = at_clear_request(
        floor,
        receive(registry, channel_id, &body, &actor, operation, local, None),
    )
    .await;
    let status = StatusCode::from_u16(status).map_err(|_| unavailable())?;
    let mut response = (status, Json(body)).into_response();
    if let Some(deliveries) = deliveries {
        response.headers_mut().insert(
            NODE_DELIVERIES,
            deliveries.parse().map_err(|_| unavailable())?,
        );
    }
    Ok(response)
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
    require_full(&state)?;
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

fn require_full(state: &AppState) -> Result<(), Reply> {
    if !state.config.cluster.runtime_profile.is_full() {
        return Err(refusal(StatusCode::FORBIDDEN, "Full server required"));
    }
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadMode {
    tui: Option<bool>,
    #[serde(default)]
    confirm_new: bool,
}

pub async fn thread_mode(
    State(state): State<AppState>,
    Path(id): Path<String>,
    principal: Option<Extension<RequestPrincipal>>,
    body: Result<Json<ThreadMode>, JsonRejection>,
) -> Result<Reply, Reply> {
    require_full(&state)?;
    let (channel, request) = channel_request(&id, body)?;
    if request.confirm_new && request.tui != Some(true) {
        return Err(refusal(
            StatusCode::BAD_REQUEST,
            "confirm_new requires tui=true",
        ));
    }
    #[cfg(not(unix))]
    {
        let _ = (channel, principal);
        Err(refusal(StatusCode::NOT_IMPLEMENTED, "Unix server required"))
    }
    #[cfg(unix)]
    {
        let actor = api_actor(principal);
        let (provider, mode, notice) = super::channel_registry(&state)?
            .thread_mode(channel, request.tui, request.confirm_new, &actor)
            .await
            .map_err(|error| channel_error(error, "channel has no provider binding"))?;
        let mode = mode.ok_or_else(|| refusal(StatusCode::CONFLICT, notice.clone()))?;
        Ok((
            StatusCode::OK,
            Json(
                json!({"channel_id":channel.to_string(), "provider":provider.as_str(), "mode":mode, "notice":notice}),
            ),
        ))
    }
}

fn api_actor(principal: Option<Extension<RequestPrincipal>>) -> String {
    let caller = principal
        .and_then(|Extension(principal)| principal.claimed_agent_id)
        .unwrap_or_else(|| "anonymous".into());
    format!("api:{caller}")
}

pub async fn get_settings(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, Reply> {
    let channel = respond::channel_id(&id)?;
    super::channel_registry(&state)?
        .read_channel_settings(channel)
        .await
        .map(Json)
        .map_err(|error| channel_error(error, "channel has no provider binding"))
}
