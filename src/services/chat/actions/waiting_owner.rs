use crate::domain::ids::{ChannelId, MessageId};
use crate::services::cluster::intake_router_hook::{SessionOwnerResolution, resolve_session_owner};
use crate::services::session_forwarding::{
    ForwardCallerContext, ForwardResolution, enforce_receiver_fence, forward_json_response,
    is_forwarded_request, load_cancel_turn_session, resolve_forward_target, trusted_request,
};
use axum::Json;
use axum::http::{HeaderMap, Method, StatusCode};
use serde_json::{Value, json};

pub enum WaitingCall {
    List,
    Cancel(Option<MessageId>),
}

pub async fn ask_owner(
    context: &ForwardCallerContext,
    headers: &HeaderMap,
    channel: ChannelId,
    provider: &str,
    call: WaitingCall,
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
        LiveLocal { .. } => return Ok(None),
        NoOwner => {
            let session = load_cancel_turn_session(pool, &id).await;
            let session = session.map_err(|error| error.to_string())?;
            let node = session
                .filter(|session| {
                    let named = session.provider_name.as_deref();
                    session.match_rank < 2
                        && named.is_some_and(|name| name.eq_ignore_ascii_case(provider))
                })
                .and_then(|session| session.execution_node)
                .map(|node| node.trim().to_owned());
            match node {
                Some(node) if !node.is_empty() && node != local => node,
                _ => return Ok(None),
            }
        }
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
        WaitingCall::Cancel(message) => {
            let mut body = json!({"provider": provider});
            if let Some(message) = message {
                body["message_id"] = json!(message.to_string());
            }
            trusted_request(context, &target, Method::POST, &format!("{path}/cancel"))
                .map(|request| request.json(&body))
        }
    };
    let (status, Json(body)) = match request {
        Ok(request) => forward_json_response(request, "queued inputs", &target).await,
        Err(refused) => refused,
    };
    Ok(Some((status, body)))
}
