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
    let response = route(&context, &pool, Some(&HeaderMap::new()), "agent", &body)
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
        route(&context, &pool, Some(&headers), "agent", &body)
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
        route(&context, &pool, Some(&headers), "agent", &body)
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
    Card,
    Unavailable,
    Refused,
    NoEndpoint,
    Session,
    Reassigned,
    Transferred,
    Interrupted,
}

#[cfg(unix)]
async fn handoff_route_case(provider: &str, channel: u64, parent: u64, owner: HandoffOwner) {
    use crate::config::ClusterNodeConfig;
    use crate::server::routes::{agent_input_tests::desktop_handoff, domains};
    use crate::services::discord::health::{
        hold_busy_channel, queue_texts, register_inject_runtime_for_provider,
        set_human_input_auth_for_tests,
    };
    use crate::services::provider::ProviderKind;
    use crate::services::session_forwarding::loopback_seam::allow_loopback_for_test;
    use axum::{
        Extension, Router,
        body::{Body, to_bytes},
        extract::{ConnectInfo, Request},
        middleware::map_request,
    };
    use std::sync::Arc;

    let _isolation = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let input = json!({"source":"handoff", "text":"continue", "provider":provider, "channel_id":channel.to_string(),
        "handoff_parent":parent,"author_discord_user_id":"200","origin_id":format!("handoff:{}", "a".repeat(64))});
    let available = !matches!(owner, HandoffOwner::Unavailable);
    let reassigned = matches!(owner, HandoffOwner::Reassigned);
    let card = matches!(owner, HandoffOwner::Card);
    let actual = channel == parent && available;
    if actual {
        sqlx::query(
            "INSERT INTO agents(id,name,provider,discord_channel_id) VALUES('agent','agent',$1,$2)",
        )
        .bind(provider)
        .bind(channel.to_string())
        .execute(&pool)
        .await
        .unwrap();
    }
    match owner {
        HandoffOwner::Active
        | HandoffOwner::Unavailable
        | HandoffOwner::Card
        | HandoffOwner::Refused
        | HandoffOwner::NoEndpoint => {
            for (raw, instance) in [(parent, "a"), (channel, "b")] {
                sqlx::query("INSERT INTO intake_session_owners(provider,raw_channel_id,owner_instance_id,generation,status)
                    VALUES ($1,$2,$3,1,'active') ON CONFLICT (provider,raw_channel_id,generation) DO UPDATE SET owner_instance_id=EXCLUDED.owner_instance_id")
                    .bind(provider).bind(raw.to_string()).bind(instance).execute(&pool).await.unwrap();
            }
            leftover_session(&pool, provider, channel, "a").await;
        }
        HandoffOwner::Session | HandoffOwner::Transferred | HandoffOwner::Interrupted => {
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
    config.server.auth_token = None;
    config.discord.owner_id = Some(200);
    let node = ClusterNodeConfig {
        trusted_forward_origin: Some(url.clone()),
        allow_private_forwarding: true,
        allow_insecure_http_forwarding: true,
    };
    for id in ["a", "b"] {
        config.cluster.nodes.insert(id.into(), node.clone());
    }
    let registry = Arc::new(HealthRegistry::new());
    let shared = register_inject_runtime_for_provider(
        &registry,
        &[channel],
        Some(pool.clone()),
        ProviderKind::from_str(provider).unwrap(),
    )
    .await;
    let expected = match owner {
        HandoffOwner::Refused => {
            set_human_input_auth_for_tests(&shared, Some(100), vec![], false).await;
            "failed"
        }
        HandoffOwner::NoEndpoint | HandoffOwner::Transferred => "unconfirmed",
        _ => "delivered",
    };
    let _busy = if actual {
        Some(hold_busy_channel(&shared, channel).await)
    } else {
        None
    };
    let state = AppState {
        config: Arc::new(config),
        pg_pool: Some(pool.clone()),
        broadcast_tx: crate::eventbus::new_broadcast(),
        batch_buffer: Default::default(),
        health_registry: Some(registry),
        cluster_instance_id: Some("b".into()),
    };
    let runtime = |state: AppState| {
        Router::new().nest(
            "/api",
            domains::runtime::router(state.clone()).with_state(state),
        )
    };
    let app = runtime(state.clone()).layer(Extension(ConnectInfo(
        "100.64.0.12:50000".parse::<std::net::SocketAddr>().unwrap(),
    )));
    let tamper = card && provider == "antigravity";
    let app = app.layer(map_request(move |req: Request| async move {
        if !req.headers().contains_key("x-agentdesk-forwarded-by") {
            return req;
        }
        assert_eq!(req.uri().path(), "/api/internal/approved-input");
        let (parts, body) = req.into_parts();
        let mut reference: Value =
            serde_json::from_slice(&to_bytes(body, 256).await.unwrap()).unwrap();
        assert_eq!(reference.as_object().unwrap().len(), 2);
        if tamper {
            reference["text"] = json!("forged");
            reference["author_discord_user_id"] = json!("1");
            reference["channel_id"] = json!("2");
        }
        Request::from_parts(parts, Body::from(reference.to_string()))
    }));
    let app = if matches!(owner, HandoffOwner::NoEndpoint) {
        Router::new()
    } else {
        app
    };
    let app = if matches!(owner, HandoffOwner::Transferred) {
        use crate::server::routes::imessage_input_notice_tests::LEGACY_PREPARE_PAUSE;
        use axum::middleware::{Next, from_fn};
        use tokio::sync::Notify;
        let db = pool.clone();
        app.layer(from_fn(move |req: Request, next: Next| {
            let db = db.clone();
            async move {
                let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
                let pause = (entered.clone(), release.clone());
                let response = LEGACY_PREPARE_PAUSE.scope(pause, next.run(req));
                tokio::pin!(response);
                tokio::select! {
                    res = &mut response => res,
                    () = entered.notified() => {
                        sqlx::query("UPDATE sessions SET instance_id='c' WHERE session_key='remote'")
                            .execute(&db).await.unwrap();
                        release.notify_one();
                        response.await
                    }
                }
            }
        }))
    } else {
        app
    };
    let gateway = AppState {
        cluster_instance_id: Some("a".into()),
        health_registry: Some(Arc::new(HealthRegistry::new())),
        ..state
    };
    if available {
        let mut capabilities = json!({"agentdesk_api":{"base_url":url,"session_forwarding":true}});
        if reassigned {
            capabilities["intake_worker"] = json!({"enabled":true,"providers":[provider]});
        }
        sqlx::query("INSERT INTO worker_nodes(instance_id,status,capabilities,last_heartbeat_at) VALUES('a','online',$1,NOW()),('b','online',$1,NOW())")
            .bind(capabilities).execute(&pool).await.unwrap();
    }
    if matches!(owner, HandoffOwner::Interrupted) {
        use crate::services::cluster::node_registry::run_leader_intake_retry_maintenance_once;
        use crate::test_support::wait::{WAIT_CAP, await_within};
        let context = ForwardCallerContext::from(&gateway);
        let headers = HeaderMap::new();
        tokio::select! {
            result = route(&context, &pool, Some(&headers), "agent", &input) => panic!("{result:?}"),
            accepted = await_within(listener.accept(), WAIT_CAP) => drop(accepted.unwrap()),
        }
        let maintain = || run_leader_intake_retry_maintenance_once(&pool, "b", 60, 60, || None);
        let stored = || {
            sqlx::query_scalar::<_, String>(
                "SELECT value FROM kv_meta WHERE key LIKE 'approved:handoff:%'",
            )
            .fetch_optional(&pool)
        };
        maintain().await.unwrap();
        assert!(stored().await.unwrap().unwrap().contains("continue"));
        sqlx::query("UPDATE kv_meta SET expires_at=now() WHERE key LIKE 'approved:handoff:%'")
            .execute(&pool)
            .await
            .unwrap();
        maintain().await.unwrap();
        assert!(stored().await.unwrap().is_none());
        pool.close().await;
        db.drop().await;
        return;
    }
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let notify = async |kind: &str, id: &Value| {
        let response = client
            .post(format!("{url}/api/internal/approved-input"))
            .json(&json!({"kind":kind,"id":id,"text":"forged"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 204);
        assert!(response.bytes().await.unwrap().is_empty());
    };
    if card {
        let payload =
            crate::services::discord::chat_cards::tests::pressed(&pool, provider, channel, parent)
                .await;
        let cold = AppState {
            cluster_instance_id: Some("b".into()),
            ..gateway.clone()
        };
        let reference = json!({"kind":"a2ui_card","id":payload["origin_id"]});
        assert_eq!(
            super::receive(State(cold), Json(reference)).await,
            StatusCode::NO_CONTENT
        );
        let admitted: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM imsg_reply_obligations WHERE origin_id=$1)",
        )
        .bind(payload["origin_id"].as_str())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!admitted);
        let (status, reply) = super::super::tests::post(
            &runtime(gateway),
            "/api/agents/agent/turn/deliver",
            &payload.to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["ok"], true);
        notify("a2ui_card", &payload["origin_id"]).await;
        for path in ["agents/agent/turn/deliver", "decision"] {
            let denied = client
                .post(format!("{url}/api/{path}"))
                .json(&payload)
                .send()
                .await
                .unwrap();
            assert_eq!(denied.status().as_u16(), 403);
        }
        assert_eq!(
            queue_texts(&shared, channel).await,
            [payload["text"].as_str().unwrap()]
        );
    } else if actual {
        desktop_handoff::complete_remote(gateway, channel, expected).await;
        let (key, result): (String, String) =
            sqlx::query_as("SELECT key,value FROM kv_meta WHERE key LIKE 'approved:handoff:%'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(result, expected);
        if !matches!(owner, HandoffOwner::NoEndpoint) {
            notify("handoff", &json!(key.strip_prefix("approved:").unwrap())).await;
        }
        let message = "[도움 요청 · 완료] 화면을 다시 확인하고 이어서 진행해 주세요.\ncontinue";
        assert_eq!(
            queue_texts(&shared, channel).await,
            (expected == "delivered").then_some(message).as_slice()
        );
    } else {
        let context = ForwardCallerContext::from(&gateway);
        let (status, Json(body)) = route(&context, &pool, Some(&HeaderMap::new()), "agent", &input)
            .await
            .unwrap_err();
        if !available {
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        } else {
            assert_eq!(body["resume_status"], "failed");
            let pressed = crate::services::discord::chat_cards::tests::pressed(
                &pool, provider, channel, parent,
            )
            .await;
            if matches!(owner, HandoffOwner::Active) {
                sqlx::query("UPDATE discord_chat_cards SET expires_at=now()")
                    .execute(&pool)
                    .await
                    .unwrap();
            } else {
                sqlx::query("INSERT INTO intake_session_owners(provider,raw_channel_id,owner_instance_id,generation,status)
                    VALUES ($1,$2,'a',1,'active')").bind(provider).bind(channel.to_string()).execute(&pool).await.unwrap();
            }
            notify("a2ui_card", &pressed["origin_id"]).await;
            notify("a2ui_card", &json!("absent")).await;
            let pending: bool =
                sqlx::query_scalar("SELECT delivery_state='pending' FROM discord_chat_cards")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert!(pending);
        }
        assert!(queue_texts(&shared, channel).await.is_empty());
        assert!(queue_texts(&shared, parent).await.is_empty());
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
        let routed = route(&context, &pool, Some(&HeaderMap::new()), "agent", &body).await;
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

#[cfg(unix)]
#[tokio::test]
async fn tokenless_codex_button_to_the_channel_owner_once_pg() {
    handoff_route_case("codex", 1016015, 1016015, HandoffOwner::Card).await;
}

#[cfg(unix)]
#[tokio::test]
async fn agy_owner_uses_only_the_pressed_payload_once_pg() {
    handoff_route_case("antigravity", 1016016, 1016016, HandoffOwner::Card).await;
}

#[cfg(unix)]
#[tokio::test]
async fn handoff_owner_refusal_and_missing_endpoint_leave_only_the_outcome_pg() {
    handoff_route_case("claude", 1016017, 1016017, HandoffOwner::Refused).await;
    handoff_route_case("claude", 1016018, 1016018, HandoffOwner::NoEndpoint).await;
}

#[cfg(unix)]
#[tokio::test]
async fn handoff_moved_during_preflight_never_reaches_old_owner_pg() {
    handoff_route_case("claude", 1016019, 1016019, HandoffOwner::Transferred).await;
}

#[cfg(unix)]
#[tokio::test]
async fn interrupted_handoff_expires_with_cluster_maintenance_pg() {
    handoff_route_case("claude", 1016020, 1016020, HandoffOwner::Interrupted).await;
}
