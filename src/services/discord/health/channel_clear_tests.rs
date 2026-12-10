use std::sync::atomic::Ordering;

use axum::http::StatusCode;
use poise::serenity_prelude::ChannelId;
use serde_json::{Value, json};

use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::discord::commands::SESSION_CLEARED_RESPONSE;
use crate::services::discord::herdr_terminate::test_turn;
use crate::services::discord::host_defer_gate::tests::map_channel;
use crate::services::discord::shared_state::test_rest;

const CHANNEL: u64 = 8_979_001;
const AUTH: &str = "i8979-channel-clear";

async fn post_clear(app: &axum::Router, body: Value) -> (StatusCode, Value) {
    let bearer = format!("Bearer {AUTH}");
    let headers = [
        ("authorization", bearer.as_str()),
        ("content-type", "application/json"),
        ("x-agent-id", "project-agentdesk"),
    ];
    let uri = format!("/channels/{CHANNEL}/clear");
    crate::server::routes::cancel_route_test_post(app, &uri, &headers, &body.to_string()).await
}

fn assert_notice_posted(log: &std::sync::Mutex<Vec<(String, u64)>>, outcome: &Value) {
    let id: u64 = outcome["notice_message_id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .unwrap_or_else(|| panic!("notice posted: {outcome}"));
    assert!(log.lock().unwrap().contains(&("POST".to_string(), id)));
}

#[tokio::test]
async fn http_clear_runs_the_text_clear_path_on_running_and_idle_channels_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (shared, registry) =
        crate::services::discord::host_teardown_fixture_test_host::runtime(&pool).await;
    let channel = ChannelId::new(CHANNEL);
    map_channel(&shared, channel, "i8979").await;
    let token = test_turn::start(&shared, channel, 51, "turn-a").await;
    let (rest_log, _rest) = test_rest::recording_mock(7_000, CHANNEL).await;
    let mut config = crate::config::Config::default();
    config.server.auth_token = Some(AUTH.into());
    let app = crate::server::routes::cancel_route_test_app(
        config,
        Some(pool.clone()),
        Some(registry.clone()),
        "node-i8979",
    );

    let (status, running) = post_clear(
        &app,
        json!({"reason": "stuck adoption", "provider": "claude"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{running}");
    assert_eq!(
        (
            &running["cleared"],
            &running["refused"],
            &running["channel_id"]
        ),
        (&json!(true), &json!(false), &json!(CHANNEL.to_string())),
        "a running turn is stopped and cleared as !clear does, not refused: {running}"
    );
    assert!(
        running["notice"]
            .as_str()
            .is_some_and(|notice| notice.contains(SESSION_CLEARED_RESPONSE)),
        "{running}"
    );
    assert_notice_posted(&rest_log, &running);
    assert!(
        token.cancelled.load(Ordering::SeqCst),
        "running turn stopped"
    );
    assert!(
        shared
            .mailbox(channel)
            .snapshot()
            .await
            .cancel_token
            .is_none()
    );

    let (status, idle) = post_clear(&app, json!({"reason": "fresh start"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{idle}");
    let (status, idle) =
        post_clear(&app, json!({"reason": "fresh start", "provider": "claude"})).await;
    assert_eq!(status, StatusCode::OK, "{idle}");
    assert_eq!(
        (&idle["cleared"], &idle["refused"]),
        (&json!(true), &json!(false))
    );
    assert_notice_posted(&rest_log, &idle);

    let rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT actor, detail->>'command', detail->>'reason'
         FROM audit_logs WHERE action = 'reset' ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let command = Some("POST /api/channels/{id}/clear".to_string());
    let actor = "api:project-agentdesk".to_string();
    assert_eq!(
        rows,
        [
            (
                actor.clone(),
                command.clone(),
                Some("stuck adoption".into())
            ),
            (actor, command, Some("fresh start".into())),
        ]
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn api_docs_lists_channel_clear_under_clear_and_reset() {
    let axum::Json(docs) = crate::server::routes::docs::api_docs(axum::extract::Query(
        crate::server::routes::docs::ApiDocsQuery {
            format: Some("flat".into()),
            category: None,
        },
    ))
    .await
    .1;
    let endpoint = docs["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|endpoint| {
            endpoint["method"] == "POST" && endpoint["path"] == "/api/channels/{id}/clear"
        })
        .expect("POST /api/channels/{id}/clear documented");
    let description = endpoint["description"]
        .as_str()
        .unwrap()
        .to_ascii_lowercase();
    assert!(
        description.contains("clear") && description.contains("reset"),
        "{description}"
    );
    assert_eq!(endpoint["params"]["reason"]["required"], json!(true));
}
