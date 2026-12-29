use super::*;
use crate::db::postgres::shared_config::{self, Setting};
use crate::services::chat::button_cards::{claim_pending, settle};
use crate::services::cluster::{
    intake_router_hook::SessionOwnerResolution, node_registry::list_worker_nodes,
};
use crate::services::session_forwarding::{
    self as forwarding, ForwardCallerContext, ForwardResolution,
};
use axum::http::HeaderMap;
use reqwest::Method;
use sqlx::PgPool;

#[cfg(test)]
mod tests;

pub(crate) async fn handoff_owner(
    context: &ForwardCallerContext,
    pool: &PgPool,
    agent: &str,
    provider: &str,
    channel: &str,
) -> Result<Option<String>, RouteResponse> {
    let unavailable = || failure(StatusCode::SERVICE_UNAVAILABLE, "card_owner_unavailable");
    let (owner, candidates): (Option<String>, Vec<String>) = sqlx::query_as(
        "WITH active AS (SELECT owner_instance_id FROM intake_session_owners
          WHERE provider=$2 AND raw_channel_id=$1 AND status='active')
         SELECT (SELECT owner_instance_id FROM active), ARRAY(
           SELECT DISTINCT BTRIM(instance_id) FROM sessions
           WHERE NOT EXISTS (SELECT FROM active) AND COALESCE(NULLIF(thread_channel_id,''),channel_id)=$1
             AND LOWER(BTRIM(provider))=LOWER(BTRIM($2))
             AND (agent_id=$3 OR agent_id IS NULL) AND BTRIM(instance_id)<>''
             AND COALESCE(LOWER(BTRIM(status)), '') NOT IN ('disconnected','aborted'))",
    ).bind(channel).bind(provider).bind(agent).fetch_one(pool).await.map_err(|_| unavailable())?;
    if owner.is_some() {
        return Ok(owner);
    }
    let nodes = list_worker_nodes(pool, context.config.cluster.lease_ttl_secs);
    let local = context.cluster_instance_id.as_deref().unwrap_or_default();
    SessionOwnerResolution::for_handoff(candidates, local, nodes)
        .await
        .map_err(|_| unavailable())
}

pub(super) async fn route(
    context: &ForwardCallerContext,
    pool: &PgPool,
    headers: Option<&HeaderMap>,
    agent: &str,
    body: &Value,
) -> Result<u64, RouteResponse> {
    let handoff = body["source"] == "handoff";
    let unavailable = || failure(StatusCode::SERVICE_UNAVAILABLE, "card_owner_unavailable");
    let local = context.cluster_instance_id.as_deref();
    let (logical, owner) = if handoff {
        let parent = body["handoff_parent"].as_u64().ok_or_else(unavailable)?;
        let provider = body["provider"].as_str().ok_or_else(unavailable)?;
        let channel = body["channel_id"].as_str().ok_or_else(unavailable)?;
        (
            parent,
            handoff_owner(context, pool, agent, provider, channel).await?,
        )
    } else {
        let (logical, owner): (i64, Option<String>) = sqlx::query_as(
            "SELECT COALESCE(parent_channel_id,channel_id), (SELECT owner_instance_id FROM intake_session_owners
              WHERE provider=$1::jsonb->>'provider' AND raw_channel_id=$1::jsonb->>'channel_id' AND status='active')
             FROM discord_chat_cards
             WHERE card_token=split_part($1::jsonb->>'origin_id',':',2) AND agent_id=$2 AND pending_payload=$1
               AND pending_origin=$1->>'origin_id' AND pending_user_id::text=$1->>'author_discord_user_id'
               AND channel_id::text=$1->>'channel_id' AND provider=$1->>'provider'
               AND expires_at>now() AND delivery_state IN ('pending','confirmed','unknown')",
        )
        .bind(body).bind(agent).fetch_optional(pool).await.map_err(|_| unavailable())?
        .ok_or_else(|| failure(StatusCode::FORBIDDEN, "invalid_card_input"))?;
        (logical as u64, owner)
    };
    if owner.is_some() && local.is_none_or(|id| id.trim().is_empty()) {
        return Err(failure(StatusCode::CONFLICT, "card_owner_unknown"));
    }
    let Some(headers) = headers else {
        return (owner.is_some() && owner.as_deref() == local)
            .then_some(logical)
            .ok_or_else(unavailable);
    };
    forwarding::enforce_receiver_fence(headers, owner.as_deref(), local)?;
    match forwarding::resolve_forward_target(context, owner.as_deref(), pool).await {
        ForwardResolution::Local => Ok(logical),
        ForwardResolution::Unavailable { status, body } => Err((status, Json(body))),
        ForwardResolution::Forward(target) => {
            let path = "/api/internal/approved-input";
            let req = forwarding::trusted_request(context, &target, Method::POST, path)?;
            let id = body["origin_id"].as_str().ok_or_else(unavailable)?;
            let setting = Setting("approved", id);
            if handoff {
                let payload = json!([agent, body]).to_string();
                if !setting
                    .insert_if_absent(pool, &payload)
                    .await
                    .unwrap_or(false)
                {
                    return Err(unavailable());
                }
            }
            let reference = json!({"kind":body["source"],"id":id});
            let _ = req.json(&reference).send().await;
            if !handoff {
                let query = sqlx::query_scalar(
                    "SELECT delivery_state='confirmed' FROM discord_chat_cards
                    WHERE card_token=split_part($1,':',2) AND pending_origin=$1",
                );
                let ok = query.bind(id).fetch_one(pool).await.unwrap_or(false);
                let status = match ok {
                    true => StatusCode::OK,
                    false => StatusCode::ACCEPTED,
                };
                return Err((status, Json(json!({"remote":true,"ok":ok}))));
            }
            let result = shared_config::handoff_result(pool, id)
                .await
                .unwrap_or_else(|_| "unconfirmed".into());
            Err((StatusCode::OK, Json(json!({"resume_status":result}))))
        }
    }
}

pub(in crate::server::routes) async fn receive(
    State(state): State<AppState>,
    Json(reference): Json<Value>,
) -> StatusCode {
    if reference["kind"] == "imessage_channel" {
        return match super::channel::receive(&state, &reference).await {
            Some(()) => StatusCode::NO_CONTENT,
            None => StatusCode::SERVICE_UNAVAILABLE,
        };
    }
    let _ = consume(&state, &reference).await;
    StatusCode::NO_CONTENT
}

async fn consume(state: &AppState, reference: &Value) -> Option<()> {
    let pool = state.pg_pool_ref()?;
    let id = reference["id"].as_str()?;
    let setting = Setting("approved", id);
    let (agent, body): (String, Value) = match reference["kind"].as_str()? {
        "handoff" => {
            let value = setting.read(pool).await.ok()??;
            serde_json::from_str(&value).ok()?
        }
        "a2ui_card" => sqlx::query_as("SELECT agent_id,pending_payload FROM discord_chat_cards
            WHERE card_token=split_part($1,':',2) AND pending_origin=$1 AND delivery_state='pending' AND status='active' AND expires_at>now()")
            .bind(id).fetch_one(pool).await.ok()?,
        _ => return None,
    };
    if body["source"] != reference["kind"] || body["origin_id"] != id {
        return None;
    }
    let parent = route(&state.into(), pool, None, &agent, &body).await.ok()?;
    let handoff = body["source"] == "handoff";
    let local = state.cluster_instance_id.as_deref()?;
    let caller = if handoff {
        let payload = json!([agent, body]).to_string();
        shared_config::claim_handoff(pool, id, &payload, local)
            .await
            .ok()?
            .then_some(HumanInputCaller::CompletedHandoff)?
    } else {
        HumanInputCaller::LocalProcess
    };
    let mut approval = Approval {
        parent,
        card: (!handoff).then_some((local, &body)),
    };
    let raw = serde_json::to_vec(&body).ok()?;
    let headers = HeaderMap::new();
    let reply = deliver(caller, state, &agent, headers, &raw, Some(&mut approval)).await;
    if handoff {
        let result = resume_status(reply, &body["channel_id"]).0;
        setting.exchange(pool, "unconfirmed", result).await.ok()?;
    } else {
        let previous = approval.card.map_or("unknown", |_| "pending");
        settle(pool, &body, reply.0.as_u16(), &reply.1.0, previous)
            .await
            .ok()?;
    }
    Some(())
}

pub(super) struct Approval<'a> {
    pub(super) parent: u64,
    card: Option<(&'a str, &'a Value)>,
}

pub(super) async fn claim(
    pool: &PgPool,
    approval: Option<&mut Approval<'_>>,
) -> Result<(), HumanInputError> {
    let Some((local, body)) = approval.and_then(|a| a.card.take()) else {
        return Ok(());
    };
    claim_pending(pool, local, body)
        .await
        .then_some(())
        .ok_or_else(|| HumanInputError::RuntimeUnavailable("card unavailable".into()))
}
