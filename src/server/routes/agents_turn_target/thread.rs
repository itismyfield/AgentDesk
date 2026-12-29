use std::time::Duration;

use crate::domain::ids::ChannelId;
use axum::{Json, http::StatusCode};
use serde_json::json;

use super::{AgentTurnTarget, resolve_direct_bound_target, target_error};
use crate::db::agents::AgentChannelBindings;
use crate::services::discord::health::{HealthRegistry, ThreadTurnRuntime};

type TargetError = (StatusCode, Json<serde_json::Value>);

pub(super) async fn resolve(
    registry: Option<&HealthRegistry>,
    bindings: &AgentChannelBindings,
    agent: &str,
    provider: Option<&str>,
    raw: &str,
) -> Result<AgentTurnTarget, TargetError> {
    let forbidden = || {
        target_error(
            StatusCode::FORBIDDEN,
            format!("channel override {raw} is not allowed for agent {agent}"),
        )
    };
    let channel = raw
        .parse::<u64>()
        .ok()
        .filter(|id| *id != 0)
        .map(ChannelId::new)
        .ok_or_else(forbidden)?;
    let matched =
        resolve_direct_bound_target(bindings, agent, None, None).map_err(|_| forbidden())?;
    if matched.channel_id == 0 {
        return Err(forbidden());
    }
    let read = ThreadTurnRuntime::read(
        registry.ok_or_else(parent_unverified)?,
        ChannelId::new(matched.channel_id),
        &matched.provider,
        channel,
    );
    let (parent, runtime) = tokio::time::timeout(Duration::from_secs(5), read)
        .await
        .map_err(|_| parent_unverified())?
        .map_err(|_| parent_unverified())?;
    if parent != Some(matched.channel_id) {
        return Err(forbidden());
    }
    if !runtime.parent_consistent() {
        return Err(parent_unverified());
    }
    let mut target =
        resolve_direct_bound_target(bindings, agent, provider, Some(&matched.primary_channel))?;
    target.channel_id = channel.get();
    target.thread = Some(runtime);
    Ok(target)
}

pub(super) fn parent_unverified() -> TargetError {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"ok":false,"status":"thread_parent_unverified","retryable":true})),
    )
}
