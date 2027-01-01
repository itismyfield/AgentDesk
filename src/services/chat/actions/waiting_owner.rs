use crate::domain::ids::ChannelId;
use crate::services::cluster::intake_router_hook::{SessionOwnerResolution, resolve_session_owner};
use crate::services::session_forwarding::{
    ForwardCallerContext, ForwardResolution, enforce_receiver_fence, forward_json_response,
    is_forwarded_request, resolve_forward_target, trusted_request,
};
use axum::Json;
use axum::http::{HeaderMap, Method, StatusCode};
use serde_json::{Value, json};

pub enum WaitingCall<'a> {
    List,
    Cancel(&'a Value),
}

pub async fn ask_owner(
    context: &ForwardCallerContext,
    headers: &HeaderMap,
    channel: ChannelId,
    provider: &str,
    call: WaitingCall<'_>,
) -> Result<Option<(StatusCode, Value)>, String> {
    use SessionOwnerResolution::*;
    let (Some(pool), Some(local)) = (&context.pg_pool, context.cluster_instance_id.as_deref())
    else {
        return Ok(None);
    };
    let local = local.trim();
    let id = channel.to_string();
    let lease = context.config.cluster.lease_ttl_secs;
    let owner = match resolve_session_owner(pool, provider, &id, local, lease, false).await? {
        NoOwner | LiveLocal { .. } => return Ok(None),
        LiveForeign { instance_id, .. } | LiveForeignIncompatible { instance_id, .. } => {
            instance_id
        }
        StaleOwners { mut instance_ids } if instance_ids.len() == 1 => instance_ids.remove(0),
        StaleOwners { .. } | ConflictingLiveOwners { .. } => {
            let body =
                json!({"error": "channel owner is ambiguous", "code": "channel_owner_ambiguous"});
            return Ok(Some((StatusCode::SERVICE_UNAVAILABLE, body)));
        }
    };
    if is_forwarded_request(headers) {
        let refused = enforce_receiver_fence(headers, Some(&owner), Some(local));
        return Ok(refused.err().map(|(status, Json(body))| (status, body)));
    }
    let target = match resolve_forward_target(context, Some(&owner), pool).await {
        ForwardResolution::Local => return Ok(None),
        ForwardResolution::Forward(target) => target,
        ForwardResolution::Unavailable { status, body } => return Ok(Some((status, body))),
    };
    let path = format!("/api/channels/{id}/queued-inputs");
    let request = match call {
        WaitingCall::List => trusted_request(context, &target, Method::GET, &path)
            .map(|request| request.query(&[("provider", provider)])),
        WaitingCall::Cancel(body) => {
            trusted_request(context, &target, Method::POST, &format!("{path}/cancel"))
                .map(|request| request.json(body))
        }
    };
    let (status, Json(body)) = match request {
        Ok(request) => forward_json_response(request, "queued inputs", &target).await,
        Err(refused) => refused,
    };
    Ok(Some((status, body)))
}
