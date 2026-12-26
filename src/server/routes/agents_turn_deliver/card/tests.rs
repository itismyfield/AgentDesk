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

#[cfg(unix)]
enum HandoffOwner {
    Active,
    Unavailable,
    Session,
    Reassigned,
}

#[cfg(unix)]
async fn handoff_route_case(provider: &str, channel: u64, parent: u64, owner: HandoffOwner) {
    use crate::config::ClusterNodeConfig;
    use crate::services::discord::health::{
        hold_busy_channel, queue_texts, register_inject_runtime,
    };
    use crate::services::session_forwarding::loopback_seam::allow_loopback_for_test;
    use axum::{Router, routing::post};
    use std::sync::{Arc, Mutex};

    let _isolation = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let input = json!({"source":"handoff", "text":"continue", "provider":provider, "channel_id":channel.to_string(),
        "handoff_parent":parent,"author_discord_user_id":"200","origin_id":format!("handoff:{}", "a".repeat(64))});
    let available = !matches!(owner, HandoffOwner::Unavailable);
    let reassigned = matches!(owner, HandoffOwner::Reassigned);
    let actual = available && channel == parent;
    if actual {
        crate::db::agents::insert_agent_channels_for_tests(
            &pool,
            "agent",
            Some(&channel.to_string()),
            None,
        )
        .await;
    }
    match owner {
        HandoffOwner::Active | HandoffOwner::Unavailable => {
            for (raw, instance) in [(parent, "a"), (channel, "b")] {
                sqlx::query("INSERT INTO intake_session_owners(provider,raw_channel_id,owner_instance_id,generation,status)
                    VALUES ($1,$2,$3,1,'active') ON CONFLICT (provider,raw_channel_id,generation) DO UPDATE SET owner_instance_id=EXCLUDED.owner_instance_id")
                    .bind(provider).bind(raw.to_string()).bind(instance).execute(&pool).await.unwrap();
            }
            leftover_session(&pool, provider, channel, "a").await;
        }
        HandoffOwner::Session => {
            sqlx::query("INSERT INTO sessions(session_key,provider,status,channel_id,thread_channel_id,instance_id)
                VALUES ('remote',$1,'idle',$2,$3,'b')")
                .bind(provider).bind(parent.to_string()).bind((channel != parent).then(|| channel.to_string()))
                .execute(&pool).await.unwrap();
        }
        HandoffOwner::Reassigned => {
            crate::db::agents::insert_agent_channels_for_tests(&pool, "old-agent", None, None)
                .await;
            sqlx::query(
                "INSERT INTO sessions(session_key,provider,status,channel_id,instance_id,agent_id)
                VALUES ('previous',$1,'idle',$2,'a','old-agent'),('current',$1,'idle',$2,'b','agent')",
            )
            .bind(provider)
            .bind(channel.to_string())
            .execute(&pool)
            .await
            .unwrap();
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let _permit = allow_loopback_for_test(address);
    let url = format!("http://{address}");
    let mut config = crate::config::Config::default();
    let token = uuid::Uuid::new_v4().to_string();
    config.server.auth_token = Some(token.clone());
    config.discord.owner_id = Some(200);
    let node = ClusterNodeConfig {
        trusted_forward_origin: Some(url.clone()),
        allow_private_forwarding: true,
        allow_insecure_http_forwarding: true,
    };
    for id in ["a", "b"] {
        config.cluster.nodes.insert(id.into(), node.clone());
    }
    let context = ForwardCallerContext {
        pg_pool: Some(pool.clone()),
        config: Arc::new(config),
        cluster_instance_id: Some("a".into()),
    };
    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = calls.clone();
    let owner = ForwardCallerContext {
        cluster_instance_id: Some("b".into()),
        ..context.clone()
    };
    let target_pool = pool.clone();
    let app = Router::new().route(
        "/api/agents/agent/turn/deliver",
        post(
            move |headers: HeaderMap, Json(body): Json<Value>| async move {
                assert!(headers["authorization"].to_str().unwrap() == format!("Bearer {token}"));
                assert_eq!(headers["x-agentdesk-forwarded-by"], "a");
                assert_eq!(headers["x-agentdesk-session-owner"], "b");
                assert_eq!(
                    route(&owner, &target_pool, &headers, "agent", &body)
                        .await
                        .unwrap(),
                    parent
                );
                observed.lock().unwrap().push(body.clone());
                Json(json!({"ok":true,"channel_id":body["channel_id"],"delivery":"queued"}))
            },
        ),
    );
    let registry = Arc::new(HealthRegistry::new());
    let shared = register_inject_runtime(&registry, &[channel], Some(pool.clone())).await;
    let _busy = if actual {
        Some(hold_busy_channel(&shared, channel).await)
    } else {
        None
    };
    let state = AppState {
        config: context.config.clone(),
        pg_pool: Some(pool.clone()),
        broadcast_tx: crate::eventbus::new_broadcast(),
        batch_buffer: Default::default(),
        health_registry: Some(registry),
        cluster_instance_id: Some("b".into()),
    };
    let app = if actual {
        let forged = deliver_turn_input(
            HumanInputCaller::ServerToken,
            State(state.clone()),
            Path("agent".into()),
            None,
            HeaderMap::new(),
            input.to_string().into(),
        )
        .await;
        assert_eq!(forged.0, StatusCode::FORBIDDEN);
        Router::new()
            .route("/api/agents/{id}/turn/deliver", post(deliver_turn_input))
            .with_state(state)
    } else {
        app
    };
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap()
    });
    if available {
        let mut capabilities = json!({"agentdesk_api":{"base_url":url,"session_forwarding":true}});
        if reassigned {
            capabilities["intake_worker"] = json!({"enabled":true,"providers":[provider]});
        }
        sqlx::query("INSERT INTO worker_nodes(instance_id,status,capabilities,last_heartbeat_at) VALUES('a','online',$1,NOW()),('b','online',$1,NOW())")
            .bind(capabilities).execute(&pool).await.unwrap();
    }
    let (status, Json(body)) = route(&context, &pool, &HeaderMap::new(), "agent", &input)
        .await
        .unwrap_err();
    if available {
        assert_eq!(status, StatusCode::OK, "{body}");
        if actual {
            let replay = route(&context, &pool, &HeaderMap::new(), "agent", &input)
                .await
                .unwrap_err();
            assert_eq!((replay.0, replay.1.0), (status, body));
            assert_eq!(queue_texts(&shared, channel).await, ["continue"]);
        } else {
            assert_eq!(calls.lock().unwrap().as_slice(), &[input]);
        }
    } else {
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert!(calls.lock().unwrap().is_empty());
    }
    server.abort();
    let _ = server.await;
    drop(_busy);
    drop(shared);
    pool.close().await;
    db.drop().await;
}

async fn leftover_session(pool: &PgPool, provider: &str, channel: u64, instance: &str) {
    sqlx::query("INSERT INTO sessions(session_key,provider,status,channel_id,instance_id) VALUES($1,$2,'idle',$3,$4)")
        .bind(format!("{instance}:{channel}")).bind(provider).bind(channel.to_string()).bind(instance)
        .execute(pool).await.unwrap();
}

#[tokio::test]
async fn handoff_stays_on_its_owner_despite_a_dead_nodes_session_pg() {
    let (db, pool, _, context) = fixture().await;
    sqlx::query("INSERT INTO intake_session_owners(provider,raw_channel_id,owner_instance_id,generation,status)
        VALUES('claude','1016006','gone',0,'superseded'),('claude','1016006','b',1,'active')")
        .execute(&pool).await.unwrap();
    leftover_session(&pool, "claude", 1016006, "gone").await;
    leftover_session(&pool, "claude", 1016007, "gone").await;
    leftover_session(&pool, "claude", 1016007, "b").await;
    for channel in [1016006_u64, 1016007] {
        let body = json!({"source":"handoff","provider":"claude","channel_id":channel.to_string(),"handoff_parent":channel});
        let routed = route(&context, &pool, &HeaderMap::new(), "agent", &body).await;
        assert_eq!(routed.unwrap(), channel);
    }
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn handoff_claude_to_the_channel_owner_once_pg() {
    handoff_route_case("claude", 1016001, 1016001, HandoffOwner::Active).await;
}

#[cfg(unix)]
#[tokio::test]
async fn handoff_unavailable_agy_owner_never_receives_input_pg() {
    handoff_route_case("antigravity", 1016002, 1016002, HandoffOwner::Unavailable).await;
}

#[cfg(unix)]
#[tokio::test]
async fn handoff_remote_thread_never_delivers_to_its_parent_pg() {
    handoff_route_case("codex", 1016004, 1016003, HandoffOwner::Active).await;
    handoff_route_case("codex", 1016014, 1016013, HandoffOwner::Session).await;
}

#[cfg(unix)]
#[tokio::test]
async fn handoff_remote_session_without_intake_worker_pg() {
    handoff_route_case("claude", 1016008, 1016008, HandoffOwner::Session).await;
}

#[cfg(unix)]
#[tokio::test]
async fn handoff_ignores_another_agents_old_session_pg() {
    handoff_route_case("claude", 1016009, 1016009, HandoffOwner::Reassigned).await;
}
