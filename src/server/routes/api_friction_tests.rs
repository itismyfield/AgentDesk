use super::*;
use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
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
    crate::db::agents::insert_agent_channels_for_tests(
        &pool,
        "reporter",
        Some(&parent.to_string()),
        None,
    )
    .await;
    let mut config = crate::config::Config::default();
    config.server.auth_token = Some("fixture".into());
    let app = app_with(config, Some(pool.clone()), Some(registry), "test-node");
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
    let send = async |execution: Option<&str>, body: &serde_json::Value| {
        let mut headers = vec![
            ("content-type", "application/json"),
            ("authorization", "Bearer fixture"),
            ("x-agent-id", "other"),
        ];
        if let Some(nonce) = execution {
            headers.push((EXECUTION_HEADER, nonce));
        }
        post(&app, "/friction", &headers, &body.to_string()).await
    };
    let mut body = json!({
        "endpoint":"GET /api/agents",
        "friction_type":"missing-docs",
        "summary":"Missing response fields"
    });
    assert_eq!(send(None, &body).await.0, StatusCode::FORBIDDEN);
    let (synthetic, _) = start(headless, reserve_headless_turn().user_msg_id()).await;
    assert_eq!(send(Some(&synthetic), &body).await.0, StatusCode::FORBIDDEN);
    status::end_turn(&shared, headless).await;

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
    status::end_turn(&shared, thread).await;
    assert_eq!(send(Some(&nonce), &body).await.0, StatusCode::FORBIDDEN);

    let rows: Vec<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT id, agent_id, channel_id, provider, session_key FROM api_friction_events",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    let (id, agent, channel, provider, session) = &rows[0];
    assert!(id.starts_with(&crate::db::turns::discord_turn_id(thread, message)));
    assert_eq!(agent, "reporter");
    assert_eq!(channel, &thread.to_string());
    assert_eq!(provider, "claude");
    assert_eq!(session, &key);
    pool.close().await;
    db.drop().await;
}
