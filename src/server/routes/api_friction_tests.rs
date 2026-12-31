use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, HostedState, load_hosted_execution_pg, test_support,
};
use crate::domain::ids::{MessageId, UserId};
use crate::server::routes::{cancel_route_test_app as app_with, cancel_route_test_post as post};
use crate::services::chat::input::reserve_headless_turn;
use crate::services::chat::{outbound::registry::new_registry, status};
use crate::services::provider::CancelToken;
use std::sync::Arc;

#[tokio::test]
async fn friction_post_records_one_report_for_the_live_thread_turn_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let registry = Arc::new(new_registry());
    let parent = 940_000_000_012_573;
    let thread = parent + 1;
    let message = thread + 1;
    let headless = thread + 2;
    let shared = status::register_inject_runtime_for_provider(
        &registry,
        &[thread, headless],
        Some(pool.clone()),
        crate::domain::provider::ProviderKind::Claude,
    )
    .await;
    let mut config = crate::config::Config::default();
    config.server.auth_token = Some("fixture".into());
    let router =
        |registry, db_pool| app_with(config.clone(), Some(db_pool), Some(registry), "test-node");
    let app = router(registry.clone(), pool.clone());
    let start = async |channel: u64, input: MessageId| {
        crate::services::chat::session_runtime::remember_thread_parent_for_tests(
            channel.into(),
            parent.into(),
        );
        let mut owner = test_support::owner(&channel.to_string());
        owner.discord_token_hash = shared.token_hash.clone();
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let hosted = test_support::record(&owner, &nonce, HostedState::Bound);
        let raw = test_support::wire(&hosted);
        let key = format!("claude/{}/test-node:fixture-{channel}", shared.token_hash);
        test_support::seed_session_row_hashed(
            &pool,
            &key,
            channel,
            &shared.token_hash,
            Some(raw.clone()),
        )
        .await;
        let token = Arc::new(CancelToken::new());
        assert!(
            hosted
                .claim_turn_pg(&pool, &raw, token.turn_nonce().map(str::to_owned))
                .await
                .unwrap()
        );
        let mailbox = shared.mailbox(channel.into());
        assert!(mailbox.try_start_turn(token, UserId::new(100), input).await);
        (nonce, key)
    };
    let post_report =
        async |app: &axum::Router, execution: Option<&str>, body: &serde_json::Value| {
            let mut headers = vec![
                ("content-type", "application/json"),
                ("authorization", "Bearer fixture"),
                ("x-agent-id", "other"),
            ];
            if let Some(nonce) = execution {
                headers.push((EXECUTION_HEADER, nonce));
            }
            post(app, "/friction", &headers, &body.to_string()).await
        };
    let send = async |execution: Option<&str>, body: &serde_json::Value| {
        post_report(&app, execution, body).await
    };
    let mut body = json!({
        "endpoint":"GET /api/agents",
        "friction_type":"missing-docs",
        "summary":"Missing response fields"
    });
    assert_eq!(send(None, &body).await.0, StatusCode::FORBIDDEN);
    let decision = reserve_headless_turn().for_input(
        headless.into(),
        Some("decision"),
        Some(&json!({"human_input":{"origin_id":"decision:7b0c8a52-3f0e-4c57-9a4e-0d0a5b6c7d8e"}})),
    ).user_msg_id();
    let (execution, decision_key) = start(headless, decision).await;
    let (status, reply) = send(Some(&execution), &body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(reply["error"], "No agent is bound to the current session");
    crate::db::agents::insert_agent_channels_for_tests(
        &pool,
        "reporter",
        Some(&parent.to_string()),
        "claude",
    )
    .await;
    assert_eq!(
        send(Some(&execution), &body).await,
        (StatusCode::OK, json!({"stored":true}))
    );
    status::end_turn(&shared, headless).await;

    let restarted = Arc::new(new_registry());
    let recovered =
        status::register_inject_runtime(&restarted, &[headless], Some(pool.clone())).await;
    let after_restart = router(restarted, pool.clone());
    assert_eq!(
        post_report(&after_restart, Some(&execution), &body).await.0,
        StatusCode::FORBIDDEN
    );
    let HostedLookup::Found(observation) =
        load_hosted_execution_pg(&pool, HostedLookupKey::SessionKey(&decision_key)).await
    else {
        panic!("missing persisted execution");
    };
    let token =
        CancelToken::from_persisted_turn_nonce(observation.turn_nonce(&pool).await.unwrap());
    assert!(
        recovered
            .mailbox(headless.into())
            .try_start_turn(Arc::new(token), UserId::new(100), decision)
            .await
    );
    assert_eq!(
        post_report(&after_restart, Some(&execution), &body).await,
        (StatusCode::OK, json!({"stored":false}))
    );
    status::end_turn(&recovered, headless).await;

    let (nonce, key) = start(thread, MessageId::new(message)).await;
    let (status, reply) = send(Some(&nonce), &json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(reply["error"].as_str().unwrap().contains("endpoint"));
    for (key, value) in [("channel_id", "123"), ("summary", " ")] {
        let mut invalid = body.clone();
        invalid[key] = json!(value);
        let (status, reply) = send(Some(&nonce), &invalid).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(reply["error"].as_str().unwrap().contains(key));
    }
    let first = send(Some(&nonce), &body).await;
    assert_eq!(first, (StatusCode::OK, json!({"stored":true})));
    body["friction_type"] = json!("Missing docs");
    let replay = send(Some(&nonce), &body).await;
    assert_eq!(replay, (StatusCode::OK, json!({"stored":false})));
    let broken = db.connect_and_migrate_with_max_connections(1).await;
    sqlx::query("CREATE TEMP TABLE agents (id text)")
        .execute(&broken)
        .await
        .unwrap();
    let unavailable = router(registry, broken.clone());
    let (status, reply) = post_report(&unavailable, Some(&nonce), &body).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(reply["context"]["reason"], "database_unavailable");
    broken.close().await;

    status::end_turn(&shared, thread).await;
    assert_eq!(send(Some(&nonce), &body).await.0, StatusCode::FORBIDDEN);

    let rows: Vec<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT id, agent_id, channel_id, provider, session_key FROM api_friction_events ORDER BY channel_id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    for ((id, agent, channel, provider, session), (target, input, expected_key)) in
        rows.iter().zip([
            (thread, message, key),
            (headless, decision.get(), decision_key),
        ])
    {
        assert!(id.starts_with(&crate::db::turns::discord_turn_id(target, input)));
        assert_eq!(agent, "reporter");
        assert_eq!(channel, &target.to_string());
        assert_eq!(provider, "claude");
        assert_eq!(session, &expected_key);
    }
    pool.close().await;
    db.drop().await;
}
