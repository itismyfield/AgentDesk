use super::*;
async fn fixture() -> (
    crate::db::test_postgres_db::TestPostgresDb,
    PgPool,
    Value,
    ForwardCallerContext,
) {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let token = uuid::Uuid::new_v4().simple().to_string();
    let body = json!({"channel_id":"792131","author_discord_user_id":"9","provider":"claude","origin_id":format!("a2ui:{token}:r1:0"),"source":"a2ui_card","text":"yes"});
    sqlx::query("INSERT INTO discord_chat_cards(card_token,agent_id,channel_id,parent_channel_id,provider,card_message_id,snapshot,pending_origin,pending_payload,pending_user_id,delivery_state,expires_at)
        VALUES($1,'agent',792131,792130,'claude',42,'{}',$2,$3,9,'pending',now()+interval '1 hour')")
        .bind(token).bind(body["origin_id"].as_str()).bind(&body).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO intake_session_owners(provider,raw_channel_id,owner_instance_id,generation,status)
        VALUES('claude','792130','a',1,'active'),('claude','792131','b',1,'active')").execute(&pool).await.unwrap();
    let context = ForwardCallerContext {
        pg_pool: Some(pool.clone()),
        config: std::sync::Arc::new(crate::config::Config::default()),
        cluster_instance_id: Some("b".into()),
    };
    (db, pool, body, context)
}

#[tokio::test]
async fn card_unavailable_owner_keeps_pending_pg() {
    let (db, pool, body, mut context) = fixture().await;
    context.cluster_instance_id = Some("a".into());
    let response = route(&context, &pool, &HeaderMap::new(), "agent", &body)
        .await
        .unwrap_err();
    assert_eq!(response.0, StatusCode::SERVICE_UNAVAILABLE);
    let (state, origin): (String, String) =
        sqlx::query_as("SELECT delivery_state,pending_origin FROM discord_chat_cards")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(state, "pending");
    assert_eq!(body["origin_id"], origin);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn gateway_a_owner_b_thread_cold_cache_pg() {
    let (db, pool, body, context) = fixture().await;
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
