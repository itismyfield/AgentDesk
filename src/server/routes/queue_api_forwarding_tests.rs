//! Direct cancel rejects legacy home-stop envelopes before reaching the ordinary cancel service.
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde_json::Value;
use tower::ServiceExt;

use super::super::{AppState, domains};

const TOKEN: &str = "home-stop-route-token";

pub(crate) fn app_with(
    config: crate::config::Config,
    pool: Option<sqlx::PgPool>,
    registry: Option<Arc<crate::services::discord::health::HealthRegistry>>,
    holder: &str,
) -> Router {
    let broadcast_tx = crate::eventbus::new_broadcast();
    let state = AppState {
        pg_pool: pool,
        engine: crate::ke_engine_test_host::policy_engine(&config).expect("policy engine"),
        config: Arc::new(config),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: registry,
        cluster_instance_id: Some(holder.into()),
    };
    domains::runtime::router(state.clone()).with_state(state)
}

fn app() -> Router {
    let mut config = crate::config::Config::default();
    config.server.auth_token = Some(TOKEN.into());
    app_with(config, None, None, "holder-a")
}

pub(crate) async fn post(
    app: &Router,
    uri: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (StatusCode, Value) {
    post_from_peer(app, uri, headers, body, "192.0.2.1:1234").await
}

async fn post_from_peer(
    app: &Router,
    uri: &str,
    headers: &[(&str, &str)],
    body: &str,
    peer: &str,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(Method::POST).uri(uri);
    for (key, value) in headers {
        request = request.header(*key, *value);
    }
    let mut request = request.body(Body::from(body.to_owned())).unwrap();
    request.extensions_mut().insert(axum::extract::ConnectInfo(
        peer.parse::<std::net::SocketAddr>().unwrap(),
    ));
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test(flavor = "current_thread")]
async fn f1_direct_cancel_refuses_the_envelope_before_the_service_and_keeps_legacy_bodies() {
    let app = app();
    super::CANCEL_SERVICE_ENTRIES.with(|count| count.set(0));
    let bearer = format!("Bearer {TOKEN}");
    let auth = [(header::AUTHORIZATION.as_str(), bearer.as_str())];
    let envelope =
        serde_json::json!({"v": 1, "request_id": "old-request", "channel_id": "5340300900",
        "provider": "claude", "expected_holder": "holder-a", "home_epoch": 7,
        "surface": "slash_stop", "intent": "user_stop", "force": false})
        .to_string();
    let uri = "/turns/5340300900/cancel";
    let (status, body) = post(&app, uri, &auth, &envelope).await;
    assert_eq!(
        super::CANCEL_SERVICE_ENTRIES.with(|count| count.get()),
        0,
        "v1 must not enter the direct cancel service"
    );
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["context"]["code"], "home_stop_envelope_on_cancel",
        "{body}"
    );
    for field in [
        "{\"request_id\":\"x\",\"force\":false}",
        "{\"home_epoch\":1}",
    ] {
        assert_eq!(
            post(&app, uri, &auth, field).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(super::CANCEL_SERVICE_ENTRIES.with(|count| count.get()), 0);
    // Legacy bodies reach the service, which here has no pool: never the envelope refusal.
    for legacy in [
        "",
        "{\"force\":true}",
        "{\"force\":false,\"note\":1}",
        "junk",
    ] {
        let (status, body) = post(&app, &format!("{uri}?force=true"), &auth, legacy).await;
        assert_ne!(status, StatusCode::BAD_REQUEST, "{legacy}: {body}");
    }
}

async fn call_queued_inputs(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    let request = request.extension(super::super::auth::loopback_peer());
    let body = body.map_or_else(Body::empty, |body| Body::from(body.to_string()));
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Both endpoints are mounted on the protected runtime API and listed under `/api/docs` queue.
#[tokio::test]
async fn queued_input_routes_are_mounted_and_documented() {
    let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
    let app = app_with(
        crate::config::Config::default(),
        None,
        Some(registry),
        "holder-a",
    );
    let uri = "/channels/7849740/queued-inputs";
    let (status, listed) = call_queued_inputs(&app, "GET", uri, None).await;
    assert_eq!(
        (status, &listed["count"]),
        (StatusCode::OK, &serde_json::json!(0)),
        "{listed}"
    );
    let cancel = format!("{uri}/cancel");
    let (status, none) = call_queued_inputs(
        &app,
        "POST",
        &cancel,
        Some(serde_json::json!({"message_id": "42"})),
    )
    .await;
    assert_eq!(
        (status, &none["outcome"]),
        (StatusCode::OK, &serde_json::json!("not_waiting")),
        "{none}"
    );
    let (status, _) = call_queued_inputs(
        &app,
        "POST",
        &cancel,
        Some(serde_json::json!({"message_id": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let docs = super::super::docs::api_docs_category(axum::extract::Path("queue".into())).await;
    let docs = docs.1.0.to_string();
    for path in [
        "/api/channels/{id}/queued-inputs",
        "/api/channels/{id}/queued-inputs/cancel",
    ] {
        assert!(
            docs.contains(&format!("\"{path}\"")),
            "{path} missing from /api/docs queue"
        );
    }
}

// The inject runtime helpers are unix-only (health::turn_deliver::inject_tests).
#[cfg(unix)]
#[tokio::test]
async fn waiting_input_cancel_refuses_the_non_owner_node_pg() {
    use crate::services::discord::health::{HealthRegistry, register_inject_runtime};
    use crate::services::turn_orchestrator::pending_queue_item_to_intervention;
    use poise::serenity_prelude::{ChannelId, MessageId};

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = ChannelId::new(7_849_847);
    let message = MessageId::new(1_000_000_000_000_849_747);
    sqlx::query(
        "INSERT INTO sessions (session_key, status, channel_id, instance_id, last_heartbeat)
                 VALUES ('queued-input-owner', 'turn_active', $1, 'holder-b', NOW())",
    )
    .bind(channel.get().to_string())
    .execute(&pool)
    .await
    .unwrap();
    let owner = Arc::new(HealthRegistry::new());
    let shared = register_inject_runtime(&owner, &[channel.get()], Some(pool.clone())).await;
    let pending = serde_json::from_value(serde_json::json!({
        "author_id": 7, "message_id": message.get(), "source_message_ids": [message.get()],
        "channel_id": channel.get(), "queued_generation": 5, "text": "remote input"
    }))
    .unwrap();
    let queued = pending_queue_item_to_intervention(
        pending,
        std::time::SystemTime::now(),
        std::time::Instant::now(),
    );
    let mailbox = shared.mailbox(channel);
    let persistence = adk_discord::services::discord::queue_dispatch::persistence_context(
        &shared,
        &crate::services::provider::ProviderKind::Claude,
        channel,
    );
    assert!(mailbox.enqueue(queued, persistence).await.enqueued);

    let other = app_with(
        crate::config::Config::default(),
        Some(pool.clone()),
        Some(Arc::new(HealthRegistry::new())),
        "holder-a",
    );
    let path = format!("/channels/{}/queued-inputs/cancel", channel.get());
    let request = serde_json::json!({"message_id": message.get().to_string()});
    let (status, body) = call_queued_inputs(&other, "POST", &path, Some(request)).await;
    assert_eq!(mailbox.snapshot().await.intervention_queue.len(), 1);
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["owner_instance_id"], "holder-b", "{body}");
    pool.close().await;
    db.drop().await;
}
