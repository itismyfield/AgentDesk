use super::*;
use crate::services::cluster::intake_router_hook::owner_record::{
    OwnerIdentity, read_latest_owner_in_tx,
};
use crate::services::session_forwarding::{
    self as forwarding, ForwardCallerContext, ForwardResolution,
};
use axum::http::HeaderMap;
use sqlx::PgPool;

async fn owner(
    pool: &PgPool,
    provider: &str,
    channel: &str,
) -> Result<Option<String>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let latest = read_latest_owner_in_tx(&mut tx, &OwnerIdentity::new(provider, channel)).await?;
    tx.commit().await?;
    Ok(latest
        .filter(|r| r.status == "active")
        .map(|r| r.owner_instance_id))
}

pub(super) async fn route(
    context: &ForwardCallerContext,
    pool: &PgPool,
    headers: &HeaderMap,
    agent: &str,
    body: &Value,
) -> Result<u64, RouteResponse> {
    let denied = || failure(StatusCode::FORBIDDEN, "invalid_card_input");
    let unavailable = |_| failure(StatusCode::SERVICE_UNAVAILABLE, "card_owner_unavailable");
    let channel = body["channel_id"].as_str().ok_or_else(denied)?;
    let provider = body["provider"].as_str().ok_or_else(denied)?;
    let origin = body["origin_id"].as_str().ok_or_else(denied)?;
    let token = origin
        .strip_prefix("a2ui:")
        .and_then(|s| s.split_once(':'))
        .map(|v| v.0)
        .ok_or_else(denied)?;
    let logical=sqlx::query_scalar::<_,i64>(
        "SELECT COALESCE(parent_channel_id,channel_id) FROM discord_chat_cards
        WHERE card_token=$1 AND agent_id=$2 AND channel_id::text=$3 AND provider=$4 AND pending_origin=$5
        AND pending_payload=$6 AND pending_user_id::text=$7 AND delivery_state IN ('pending','unknown','confirmed')",
    )
    .bind(token)
    .bind(agent)
    .bind(channel)
    .bind(provider)
    .bind(origin)
    .bind(body)
    .bind(body["author_discord_user_id"].as_str())
    .fetch_optional(pool).await.map_err(unavailable)?.ok_or_else(denied)?;
    let owner = owner(pool, provider, channel).await.map_err(unavailable)?;
    let local = context.cluster_instance_id.as_deref();
    forwarding::enforce_receiver_fence(headers, owner.as_deref(), local)?;
    if owner.is_some() && local.is_none_or(|id| id.trim().is_empty()) {
        return Err(failure(StatusCode::CONFLICT, "card_owner_unknown"));
    }
    if !forwarding::is_forwarded_request(headers) {
        if !crate::services::discord::chat_cards::take_pending(pool, token, body)
            .await
            .map_err(unavailable)?
            && crate::db::imsg_reply::read_obligation(pool, origin)
                .await
                .map_err(unavailable)?
                .is_none()
        {
            return Err(failure(
                StatusCode::CONFLICT,
                "card_dispatch_already_claimed",
            ));
        }
        match forwarding::resolve_forward_target(context, owner.as_deref(), pool).await {
            ForwardResolution::Local => {}
            ForwardResolution::Unavailable { status, body } => return Err((status, Json(body))),
            ForwardResolution::Forward(target) => {
                let path = format!(
                    "/api/agents/{}/turn/deliver",
                    forwarding::encode_path_segment(agent)
                );
                let request =
                    forwarding::trusted_request(context, &target, reqwest::Method::POST, &path)?;
                return Err(
                    forwarding::forward_json_response(request.json(body), "card", &target).await,
                );
            }
        }
    }
    Ok(logical as u64)
}

#[cfg(test)]
#[tokio::test]
async fn gateway_a_owner_b_thread_cold_cache_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let token = uuid::Uuid::new_v4().simple().to_string();
    let body = json!({"channel_id":"792131","author_discord_user_id":"9","provider":"claude","origin_id":format!("a2ui:{token}:r1:0"),"source":"a2ui_card","text":"yes"});
    sqlx::query("INSERT INTO discord_chat_cards(card_token,agent_id,channel_id,parent_channel_id,provider,card_message_id,snapshot,pending_origin,pending_payload,pending_user_id,delivery_state,expires_at)
        VALUES($1,'agent',792131,792130,'claude',42,'{}',$2,$3,9,'unknown',now()+interval '1 hour')")
        .bind(token).bind(body["origin_id"].as_str()).bind(&body).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO intake_session_owners(provider,raw_channel_id,owner_instance_id,generation,status)
        VALUES('claude','792130','a',1,'active'),('claude','792131','b',1,'active')").execute(&pool).await.unwrap();
    let context = ForwardCallerContext {
        pg_pool: Some(pool.clone()),
        config: std::sync::Arc::new(crate::config::Config::default()),
        cluster_instance_id: Some("b".into()),
    };
    let mut headers = HeaderMap::new();
    headers.insert("x-agentdesk-forwarded-by", "a".parse().unwrap());
    headers.insert("x-agentdesk-session-owner", "b".parse().unwrap());
    assert_eq!(
        route(&context, &pool, &headers, "agent", &body)
            .await
            .unwrap(),
        792130
    );
    sqlx::query(
        "UPDATE intake_session_owners SET owner_instance_id='c' WHERE raw_channel_id='792131'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        route(&context, &pool, &headers, "agent", &body)
            .await
            .unwrap_err()
            .0,
        StatusCode::CONFLICT
    );
    pool.close().await;
    db.drop().await;
}
