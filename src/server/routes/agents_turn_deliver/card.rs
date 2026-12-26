use super::*;
use crate::services::cluster::{
    intake_router_hook::SessionOwnerResolution, node_registry::list_worker_nodes,
};
use crate::services::discord::chat_cards::settle;
use crate::services::session_forwarding::{
    self as forwarding, ForwardCallerContext, ForwardResolution,
};
use axum::http::HeaderMap;
use reqwest::Method;
use sqlx::{PgPool, Postgres, postgres::PgArguments, query::Query};

#[cfg(test)]
mod tests;

const SESSIONS: &str = "SELECT DISTINCT BTRIM(instance_id) FROM sessions
    WHERE COALESCE(NULLIF(thread_channel_id,''),channel_id)=$1::jsonb->>'channel_id'
      AND LOWER(BTRIM(provider))=LOWER(BTRIM($1->>'provider'))
      AND (agent_id=$2 OR agent_id IS NULL) AND BTRIM(instance_id)<>''
      AND COALESCE(LOWER(BTRIM(status)), '') NOT IN ('disconnected','aborted') ORDER BY 1";

fn unavailable() -> RouteResponse {
    failure(StatusCode::SERVICE_UNAVAILABLE, "card_owner_unavailable")
}

async fn resolve(
    context: &ForwardCallerContext,
    pool: &PgPool,
    agent: &str,
    body: &Value,
) -> Result<(u64, Option<String>, Option<Vec<String>>), RouteResponse> {
    let sql = format!("SELECT logical, owner, CASE WHEN owner IS NULL AND $1::jsonb->>'source'='handoff'
         THEN ARRAY({SESSIONS}) END FROM (SELECT logical, (SELECT owner_instance_id FROM intake_session_owners
          WHERE provider=$1::jsonb->>'provider' AND raw_channel_id=$1::jsonb->>'channel_id' AND status='active') AS owner
         FROM (SELECT ($1::jsonb->>'handoff_parent')::bigint AS logical WHERE $1::jsonb->>'source'='handoff'
          UNION ALL SELECT COALESCE(parent_channel_id, channel_id) FROM discord_chat_cards
          WHERE card_token=split_part($1::jsonb->>'origin_id',':',2) AND agent_id=$2 AND pending_payload=$1
           AND pending_origin=$1->>'origin_id' AND pending_user_id::text=$1->>'author_discord_user_id'
           AND channel_id::text=$1->>'channel_id' AND provider=$1->>'provider'
           AND expires_at>now() AND delivery_state IN ('pending','confirmed','unknown')) input) target");
    let row = sqlx::query_as::<_, (i64, Option<String>, Option<Vec<String>>)>(&sql)
        .bind(body)
        .bind(agent)
        .fetch_optional(pool)
        .await
        .map_err(|_| unavailable())?;
    let (logical, mut owner, sessions) =
        row.ok_or_else(|| failure(StatusCode::FORBIDDEN, "invalid_card_input"))?;
    let local = context.cluster_instance_id.as_deref();
    if let Some(candidates) = &sessions {
        let nodes = list_worker_nodes(pool, context.config.cluster.lease_ttl_secs);
        let local = local.unwrap_or_default();
        owner = SessionOwnerResolution::for_handoff(candidates.clone(), local, nodes)
            .await
            .map_err(|_| unavailable())?;
    }
    if owner.is_some() && local.is_none_or(|id| id.trim().is_empty()) {
        return Err(failure(StatusCode::CONFLICT, "card_owner_unknown"));
    }
    Ok((logical as u64, owner, sessions))
}

pub(super) async fn route(
    context: &ForwardCallerContext,
    pool: &PgPool,
    headers: &HeaderMap,
    agent: &str,
    body: &Value,
) -> Result<u64, RouteResponse> {
    let (logical, owner, _) = resolve(context, pool, agent, body).await?;
    let local = context.cluster_instance_id.as_deref();
    let handoff = body["source"] == "handoff";
    forwarding::enforce_receiver_fence(headers, owner.as_deref(), local)?;
    match forwarding::resolve_forward_target(context, owner.as_deref(), pool).await {
        ForwardResolution::Local => Ok(logical),
        ForwardResolution::Unavailable { status, body } => Err((status, Json(body))),
        ForwardResolution::Forward(target) => {
            let path = "/api/internal/approved-input";
            let req = forwarding::trusted_request(context, &target, Method::POST, path)?;
            let id = body["origin_id"].as_str().ok_or_else(unavailable)?;
            let key = format!("approved:{id}");
            if handoff {
                sqlx::query("INSERT INTO kv_meta(key,value,expires_at) VALUES($1,$2,now()+interval '10 seconds')")
                    .bind(&key).bind(json!([agent,body]).to_string())
                    .execute(pool).await.map_err(|_|unavailable())?;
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
            let result = sqlx::query_scalar::<_, String>("UPDATE kv_meta SET value=CASE WHEN value IN ('delivered','failed') THEN value ELSE 'unconfirmed' END WHERE key=$1 RETURNING value")
                .bind(key).fetch_one(pool).await.unwrap_or_else(|_|"unconfirmed".into());
            Err((StatusCode::OK, Json(json!({"resume_status":result}))))
        }
    }
}

pub(in crate::server::routes) async fn receive(
    State(state): State<AppState>,
    Json(reference): Json<Value>,
) -> StatusCode {
    let _ = consume(&state, &reference).await;
    StatusCode::NO_CONTENT
}

async fn consume(state: &AppState, reference: &Value) -> Option<()> {
    let pool = state.pg_pool_ref()?;
    let id = reference["id"].as_str()?;
    let key = format!("approved:{id}");
    let mut previous = "pending".to_owned();
    let (agent, body): (String, Value) = match reference["kind"].as_str()? {
        "handoff" => {
            previous = sqlx::query_scalar("SELECT value FROM kv_meta WHERE key=$1 AND expires_at>now()")
                .bind(&key).fetch_one(pool).await.ok()?;
            serde_json::from_str(&previous).ok()?
        }
        "a2ui_card" => sqlx::query_as("SELECT agent_id,pending_payload FROM discord_chat_cards
            WHERE card_token=split_part($1,':',2) AND pending_origin=$1 AND delivery_state='pending' AND status='active' AND expires_at>now()")
            .bind(id).fetch_one(pool).await.ok()?,
        _ => return None,
    };
    if body["source"] != reference["kind"] || body["origin_id"] != id {
        return None;
    }
    let (parent, owner, sessions) = resolve(&state.into(), pool, &agent, &body).await.ok()?;
    let local = state.cluster_instance_id.as_deref()?;
    if owner.as_deref() != Some(local) {
        return None;
    }
    let handoff = body["source"] == "handoff";
    let sql;
    let (query, caller, claimed) = if handoff {
        sql = format!("UPDATE kv_meta SET value='unconfirmed'
          WHERE key=$3 AND value=$4 AND expires_at>clock_timestamp()
          AND COALESCE((SELECT owner_instance_id=$5 FROM intake_session_owners WHERE status='active'
          AND provider=$1::jsonb->>'provider' AND raw_channel_id=$1->>'channel_id'), ARRAY({SESSIONS})=$6)");
        let query = sqlx::query(&sql)
            .bind(&body)
            .bind(&agent)
            .bind(&key)
            .bind(&previous)
            .bind(local)
            .bind(sessions);
        (query, HumanInputCaller::CompletedHandoff, "unconfirmed")
    } else {
        let query = sqlx::query("UPDATE discord_chat_cards SET delivery_state='unknown'
          WHERE card_token=split_part($1,':',2) AND pending_origin=$1 AND pending_payload=$3 AND delivery_state='pending' AND status='active'
          AND expires_at>clock_timestamp() AND EXISTS (SELECT FROM intake_session_owners o WHERE o.provider=discord_chat_cards.provider
          AND o.raw_channel_id=discord_chat_cards.channel_id::text AND o.status='active' AND o.owner_instance_id=$2)")
            .bind(id).bind(local).bind(&body);
        (query, HumanInputCaller::LocalProcess, "unknown")
    };
    let mut expected = Some(previous.as_str());
    let approval = Approval {
        parent,
        query,
        claimed,
        expected: &mut expected,
    };
    let raw = body.to_string().into();
    let reply = deliver(caller, state, &agent, HeaderMap::new(), raw, Some(approval)).await;
    let previous = expected?;
    if handoff {
        let result = resume_status(reply, &body["channel_id"]).0;
        sqlx::query("UPDATE kv_meta SET value=$2 WHERE key=$1 AND value=$3")
            .bind(key)
            .bind(result)
            .bind(previous)
            .execute(pool)
            .await
            .ok()?;
    } else {
        settle(pool, &body, reply.0.as_u16(), &reply.1.0, previous)
            .await
            .ok()?;
    }
    Some(())
}

pub(super) struct Approval<'a, 'value> {
    pub(super) parent: u64,
    query: Query<'a, Postgres, PgArguments>,
    claimed: &'static str,
    expected: &'a mut Option<&'value str>,
}

pub(super) async fn claim(
    pool: &PgPool,
    approval: Option<Approval<'_, '_>>,
) -> Result<(), HumanInputError> {
    let Some(a) = approval else { return Ok(()) };
    if a.query
        .execute(pool)
        .await
        .is_ok_and(|r| r.rows_affected() == 1)
    {
        *a.expected = Some(a.claimed);
        Ok(())
    } else {
        *a.expected = None;
        Err(HumanInputError::RuntimeUnavailable(
            "approval unavailable".into(),
        ))
    }
}
