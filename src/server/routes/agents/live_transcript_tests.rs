use std::sync::{Arc, Mutex};

use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::{Json, Router, routing::get};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::super::queue_api::forwarding_tests::app_with;
use super::{LiveTurns, agent_live_transcripts};
use crate::app_state::AppState;
use crate::domain::provider::ProviderKind;
use crate::services::session_forwarding::loopback_seam::allow_loopback_for_test;
use crate::test_support::wait::{WAIT_CAP, await_within};
use adk_runtime::services::transcript_view::{LiveTranscriptView, TranscriptView, TurnOrigin};

const AGENT: &str = "live-agent";
const NODE: &str = "session-node";

async fn call(app: &Router, uri: &str) -> (StatusCode, Value) {
    let request = Request::get(uri).body(Body::empty()).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

#[tokio::test]
async fn live_transcripts_reach_the_session_node_and_report_when_it_is_gone_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO agents (id, name) VALUES ($1, 'Live agent')")
        .bind(AGENT)
        .execute(&pool)
        .await
        .unwrap();
    let mut config = crate::config::Config::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let _loopback = allow_loopback_for_test(address);
    let origin = format!("http://{address}");
    config.cluster.nodes.insert(
        NODE.into(),
        crate::config::ClusterNodeConfig {
            trusted_forward_origin: Some(origin.clone()),
            allow_private_forwarding: true,
            allow_insecure_http_forwarding: true,
            ..Default::default()
        },
    );
    let app = app_with(config, Some(pool.clone()), None, "http-node");
    let uri = format!("/agents/{AGENT}/transcripts/live");
    let answer = |turns: Value, status: &str, error: Value| {
        json!({"agent_id":AGENT,"turns":turns,
            "sources":{"session_node":{"status":status,"as_of":null,"error":error}}})
    };
    assert_eq!(
        call(&app, &uri).await,
        (StatusCode::OK, answer(json!([]), "ok", Value::Null))
    );
    let (status, body) = call(&app, &format!("{uri}?after=5")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["context"]["reason"], "after_requires_channel");

    sqlx::query(
        "INSERT INTO worker_nodes (instance_id, status, capabilities, last_heartbeat_at)
         VALUES ($1, 'online', $2, NOW())",
    )
    .bind(NODE)
    .bind(json!({"session_forwarding":true,"agentdesk_api":{"base_url":origin,"session_forwarding":true}}))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO sessions (session_key, agent_id, provider, status, channel_id, instance_id)
         VALUES ('host:live', $1, 'claude', 'turn_active', '42', $2)",
    )
    .bind(AGENT)
    .bind(NODE)
    .execute(&pool)
    .await
    .unwrap();
    let turns = json!([{"turn_id":"discord:42:43","status":"running","revision":7,"partial":true}]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let partly = answer(turns, "unavailable", json!("session_transcript_unreadable"));
    let (reply, asked) = (partly.clone(), seen.clone());
    let peer = Router::new().route(
        &format!("/api/agents/{AGENT}/transcripts/live"),
        get(move |uri: axum::http::Uri, headers: HeaderMap| async move {
            let header = |name: &str| headers[name].to_str().unwrap().to_owned();
            asked.lock().unwrap().push((
                uri.query().unwrap_or_default().to_owned(),
                header("x-agentdesk-forwarded-by"),
                header("x-agentdesk-session-owner"),
            ));
            Json(reply)
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, peer).await.unwrap() });
    let query = format!("{uri}?channel_id=42&after=5");
    let (status, body) = await_within(call(&app, &query), WAIT_CAP).await;
    assert_eq!((status, body), (StatusCode::OK, partly));
    assert_eq!(
        *seen.lock().unwrap(),
        [(
            "channel_id=42&after=5".into(),
            "http-node".into(),
            NODE.into()
        )]
    );

    server.abort();
    let _ = server.await;
    let (status, body) = await_within(call(&app, &query), WAIT_CAP).await;
    let gone = answer(json!([]), "unavailable", json!("session_forward_failed"));
    assert_eq!((status, body), (StatusCode::OK, gone));
    pool.close().await;
    db.drop().await;
}

struct SharedChannel;

impl LiveTurns for SharedChannel {
    async fn live_turns(
        &self,
        _: &ProviderKind,
        channel: u64,
        after: Option<u64>,
    ) -> (Vec<LiveTranscriptView>, Option<String>) {
        let turn = |message: u64, agent_id: Option<&str>, origin: &str| {
            let turn = TranscriptView {
                turn_id: format!("discord:{channel}:{message}"),
                agent_id: agent_id.map(str::to_owned),
                input_origin_ids: vec![origin.to_owned()],
                origin: (message == 43).then_some(TurnOrigin::Human),
                ..TranscriptView::default()
            };
            LiveTranscriptView::new(turn, after.unwrap_or(1), None)
        };
        let turns = [
            (43, Some(AGENT), ""),
            (44, None, ""),
            (45, Some("other-agent"), ""),
            (
                46,
                Some(AGENT),
                "routine:0f6c2b9e-6a53-4c0f-9d1e-3b8a7c5d2e10:run:2b8e4db0-8c75-4e21-9f30-5dac9e7f4a32",
            ),
            (
                47,
                Some(AGENT),
                "routine:1a7d3caf-7b64-4d10-8e2f-4c9b8d6e3f21:once",
            ),
            (48, Some(AGENT), "dlg:42:0123456789abcdef:live-agent"),
            (
                49,
                Some(AGENT),
                "decision:7b0c8a52-3f0e-4c57-9a4e-0d0a5b6c7d8e",
            ),
            (50, Some(AGENT), "press-1"),
            (51, Some(AGENT), ""),
            (52, Some(AGENT), "routine:kept"),
            (53, Some(AGENT), "decision-result:import"),
        ];
        let turns = turns.map(|(id, agent, origin)| turn(id, agent, origin));
        (turns.into(), None)
    }
}

#[tokio::test]
async fn a_shared_channel_shows_only_turns_recorded_for_the_agent_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO agents (id, name) VALUES ($1, 'Live agent')")
        .bind(AGENT)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO sessions (session_key, agent_id, provider, status, channel_id)
         VALUES ('host:live', $1, 'claude', 'idle', '42')",
    )
    .bind(AGENT)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(
        "INSERT INTO routines (id, agent_id, script_ref, name, status)
         VALUES ('0f6c2b9e-6a53-4c0f-9d1e-3b8a7c5d2e10', 'live-agent', 's', '아침 점검', 'enabled'),
                ('1a7d3caf-7b64-4d10-8e2f-4c9b8d6e3f21', 'live-agent', 's', '지운 점검', 'detached');
         INSERT INTO routine_runs (id, routine_id, status, action, turn_id)
         VALUES ('run', '0f6c2b9e-6a53-4c0f-9d1e-3b8a7c5d2e10', 'running', 'agent', 'discord:42:51');",
    )
    .execute(&pool)
    .await
    .unwrap();
    let broadcast_tx = crate::eventbus::new_broadcast();
    let state = AppState {
        pg_pool: Some(pool.clone()),
        config: Arc::new(crate::config::Config::default()),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: Some(Arc::new(SharedChannel)),
        cluster_instance_id: Some("http-node".into()),
    };
    let app = Router::new()
        .route("/agents/{id}/transcripts/live", get(agent_live_transcripts))
        .with_state(state);
    let (status, body) = call(&app, &format!("/agents/{AGENT}/transcripts/live")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let shown: Vec<_> = (body["turns"].as_array().unwrap().iter())
        .map(|turn| {
            let text = |key: &str| turn[key].as_str();
            let id = text("turn_id").unwrap();
            (id, text("origin"), text("routine_name"))
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("discord:42:43", Some("human"), None),
            ("discord:42:46", Some("routine"), Some("아침 점검")),
            ("discord:42:47", Some("routine"), None),
            ("discord:42:48", Some("agent"), None),
            ("discord:42:49", Some("decision"), None),
            ("discord:42:50", None, None),
            ("discord:42:51", Some("routine"), Some("아침 점검")),
            ("discord:42:52", None, None),
            ("discord:42:53", None, None),
        ]
    );
    pool.close().await;
    db.drop().await;
}
