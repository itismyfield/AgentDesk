use super::*;
use crate::services::session_forwarding::{
    self as forwarding, ForwardCallerContext, ForwardResolution,
};
use axum::http::HeaderMap;
use sqlx::PgPool;

#[cfg(test)]
mod tests;

pub(super) async fn route(
    context: &ForwardCallerContext,
    pool: &PgPool,
    headers: &HeaderMap,
    agent: &str,
    body: &Value,
) -> Result<u64, RouteResponse> {
    let handoff = body["source"] == "handoff";
    let query = if handoff {
        sqlx::query_as("SELECT ($1::jsonb->>'handoff_parent')::bigint, (SELECT DISTINCT node FROM (
            (SELECT CASE WHEN status='active' THEN owner_instance_id END AS node FROM intake_session_owners
             WHERE provider=$1->>'provider' AND raw_channel_id=$1->>'channel_id' ORDER BY generation DESC LIMIT 1)
            UNION SELECT NULLIF(BTRIM(instance_id),'') FROM sessions WHERE (agent_id=$2 OR agent_id IS NULL)
             AND provider=$1->>'provider' AND COALESCE(NULLIF(thread_channel_id,''),channel_id)=$1->>'channel_id'
             AND status NOT IN ('disconnected','aborted')) s WHERE node IS NOT NULL)")
    } else {
        sqlx::query_as("SELECT COALESCE(parent_channel_id, channel_id),
            (SELECT CASE WHEN o.status='active' THEN o.owner_instance_id END FROM intake_session_owners o
             WHERE o.provider=c.provider AND o.raw_channel_id=c.channel_id::text ORDER BY o.generation DESC LIMIT 1)
         FROM discord_chat_cards c WHERE card_token=split_part($1::jsonb->>'origin_id',':',2)
           AND agent_id=$2 AND pending_payload=$1 AND pending_origin=$1->>'origin_id'
           AND pending_user_id::text=$1->>'author_discord_user_id'
           AND channel_id::text=$1->>'channel_id' AND provider=$1->>'provider'
           AND expires_at>now() AND delivery_state IN ('pending','confirmed','unknown')")
    };
    let row: Option<(i64, Option<String>)> = query
        .bind(body)
        .bind(agent)
        .fetch_optional(pool)
        .await
        .map_err(|_| failure(StatusCode::SERVICE_UNAVAILABLE, "card_owner_unavailable"))?;
    let (logical, owner) =
        row.ok_or_else(|| failure(StatusCode::FORBIDDEN, "invalid_card_input"))?;
    let local = context.cluster_instance_id.as_deref();
    forwarding::enforce_receiver_fence(headers, owner.as_deref(), local)?;
    if owner.is_some() && local.is_none_or(|id| id.trim().is_empty()) {
        return Err(failure(StatusCode::CONFLICT, "card_owner_unknown"));
    }
    if forwarding::is_forwarded_request(headers) {
        return Ok(logical as u64);
    }
    match forwarding::resolve_forward_target(context, owner.as_deref(), pool).await {
        ForwardResolution::Local => Ok(logical as u64),
        ForwardResolution::Unavailable { status, body } => Err((status, Json(body))),
        ForwardResolution::Forward(target) => {
            let path = format!(
                "/api/agents/{}/turn/deliver",
                forwarding::encode_path_segment(agent)
            );
            let req = forwarding::trusted_request(context, &target, reqwest::Method::POST, &path)?;
            let request = if handoff {
                let chunks = futures::stream::iter([Ok::<_, std::io::Error>(body.to_string())]);
                req.header("content-type", "application/json")
                    .body(reqwest::Body::wrap_stream(chunks))
            } else {
                req.json(body)
            };
            Err(forwarding::forward_json_response(request, "turn/deliver", &target).await)
        }
    }
}
