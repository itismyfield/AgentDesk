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
}

#[cfg(unix)]
async fn handoff_route_case(provider: &str, channel: u64, parent: u64, owner: HandoffOwner) {
    use crate::config::ClusterNodeConfig;
    use crate::domain::provider::ProviderKind;
    use crate::server::routes::{agent_input_tests::desktop_handoff, domains};
    use crate::services::chat::status::{
        hold_busy_channel, queue_texts, register_inject_runtime_for_provider,
        set_human_input_auth_for_tests,
    };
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
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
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
        HandoffOwner::NoEndpoint => "unconfirmed",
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
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let gateway = AppState {
        cluster_instance_id: Some("a".into()),
        health_registry: Some(Arc::new(
            crate::services::chat::outbound::registry::new_registry(),
        )),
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
        let payload = crate::services::chat::button_cards::fixtures::pressed(
            &pool, provider, channel, parent,
        )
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
        let gateway = runtime(gateway);
        let path = "/api/agents/agent/turn/deliver";
        let mut wrong_channel = payload.clone();
        wrong_channel["channel_id"] = json!((channel + 1).to_string());
        let (status, _) =
            super::super::tests::post(&gateway, path, &wrong_channel.to_string()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, reply) = super::super::tests::post(&gateway, path, &payload.to_string()).await;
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
            let pressed = crate::services::chat::button_cards::fixtures::pressed(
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
async fn handoff_ignores_another_agents_old_session_pg() {
    handoff_route_case("claude", 1016009, 1016009, HandoffOwner::Reassigned).await;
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
#[test]
fn turn_requests_cannot_answer_a_permission_card_pg() {
    use super::super::tests::post;
    use crate::config::session_hosts;
    use crate::server::routes::domains;
    use crate::services::chat::{
        adk_session,
        button_cards::fixtures::{buttons, with_desk},
        runtime_store, status,
    };
    use crate::services::session_host::HostKind;
    use crate::services::turn_orchestrator::ActiveTurnKind;
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let id = 86_030_077;
    with_desk(HostKind::HerdrCore, (id, None), false, async |desk| {
        let shared = &desk.rig.shared;
        let channel = id.to_string();
        let pool = desk.rig.pool();
        crate::db::agents::insert_agent_channels_for_tests(pool, "fixture", Some(&channel), None)
            .await;
        shared.settings.write().await.allowed_channel_ids = vec![id];
        let registry = shared.health_registry().unwrap();
        registry.register("claude".into(), shared.clone()).await;
        let mut config = desk.rig.config.clone();
        config.session_hosts = session_hosts::with_boot(|boot| boot.unwrap().config().clone());
        let _generation = runtime_store::allocate_and_publish_process_generation_for_tests(true);
        let _ready = status::HostedReadyChannel::claude(id);
        let _desk_hosts = session_hosts::force_config_for_test(&config);
        let _gateway = status::test_support::gateway_ready_for_tests(shared, &[id]).await;
        let _active = status::claim_kinded(shared, id, ActiveTurnKind::UserOrAgent).await;
        config.discord.owner_id = Some(77);
        config.server.auth_token = None;
        let state = AppState {
            config: config.into(),
            pg_pool: Some(pool.clone()),
            broadcast_tx: crate::eventbus::new_broadcast(),
            batch_buffer: Default::default(),
            health_registry: Some(registry),
            cluster_instance_id: Some("test-node".into()),
        };
        let app = axum::Router::new().nest(
            "/api",
            domains::runtime::router(state.clone()).with_state(state),
        );
        let hook = desk.permission("Bash", json!({"tool_input":{"command":"printf x"}}));
        let open = buttons(&desk.shown(1).await);
        let allow = &open[0].1;
        assert!(!open[0].2 && open[0].0.contains("허용"));
        let key = adk_session::build_namespaced_session_key(
            &shared.token_hash,
            &shared.provider,
            &desk.rig.name(),
        );
        let resume = format!(
            "/api/sessions/{}/resume-previous",
            forwarding::encode_path_segment(&key)
        );
        let deliver = "/api/agents/fixture/turn/deliver";
        let input = json!({"text":"허용","author_discord_user_id":"77","channel_id":channel,"provider":"claude"});
        let mut card = input.clone();
        card["source"] = json!("a2ui_card");
        card["origin_id"] = json!(allow);
        let (code, reply) = post(&app, deliver, &card.to_string()).await;
        assert_eq!(
            (code, reply["error"].as_str()),
            (StatusCode::FORBIDDEN, Some("invalid_card_input"))
        );
        assert!(!hook.is_finished());
        assert_eq!(buttons(&desk.shown(1).await), open);
        for (path, body) in [
            (
                "/api/internal/approved-input",
                json!({"kind":"a2ui_card","id":allow,"text":"허용"}),
            ),
            (
                "/api/internal/approved-input",
                json!({"kind":"handoff","id":allow,"text":"허용"}),
            ),
            (resume.as_str(), json!({"text":"허용","custom_id":allow})),
            (
                "/api/agents/fixture/turn/start",
                json!({"prompt":"허용","channel_id":channel,"provider":"claude"}),
            ),
            (deliver, input),
        ] {
            let (code, reply) = post(&app, path, &body.to_string()).await;
            if path == "/api/internal/approved-input" {
                assert_eq!(code, StatusCode::NO_CONTENT);
            } else if path == deliver {
                assert_eq!(code, StatusCode::OK, "{reply}");
                assert_eq!(reply["delivery"], "queued", "{reply}");
            } else if path == resume {
                assert!(
                    reply["command_error"].is_string() && reply["error"] != "session not found",
                    "{code} {reply}"
                );
            } else {
                assert!(
                    code.is_success() || code == StatusCode::CONFLICT,
                    "{path} {code} {reply}"
                );
            }
            assert!(!hook.is_finished() && desk.keys().is_empty(), "{path}");
            assert_eq!(buttons(&desk.shown(1).await), open, "{path}");
            assert!(desk.core.world().sessions[0].typed.is_empty(), "{path}");
        }
        for path in [
            format!("/api/turns/{id}/cancel"),
            "/api/agents/fixture/turn/stop".into(),
        ] {
            let (code, reply) = post(
                &app,
                &path,
                &json!({"text":"허용","custom_id":allow}).to_string(),
            )
            .await;
            assert!(
                code.is_success() || code == StatusCode::CONFLICT,
                "{path} {code} {reply}"
            );
        }
        desk.hook("Stop", "", None, json!({})).await;
        assert_eq!(await_within(hook, WAIT_CAP).await.unwrap(), json!({}));
        assert!(desk.keys().is_empty());
    });
}
