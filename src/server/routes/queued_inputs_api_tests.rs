use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

async fn call(
    app: &axum::Router,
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
    let config = crate::config::Config::default();
    let broadcast_tx = crate::eventbus::new_broadcast();
    let state = super::super::AppState {
        pg_pool: None,
        engine: crate::engine::PolicyEngine::new(&config).unwrap(),
        config: Arc::new(config),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: Some(Arc::new(
            crate::services::discord::health::HealthRegistry::new(),
        )),
        cluster_instance_id: None,
    };
    let app = super::super::domains::runtime::router(state.clone()).with_state(state);
    let uri = "/channels/7849740/queued-inputs";
    let (status, listed) = call(&app, "GET", uri, None).await;
    assert_eq!(
        (status, &listed["count"]),
        (StatusCode::OK, &json!(0)),
        "{listed}"
    );
    let cancel = format!("{uri}/cancel");
    let (status, none) = call(&app, "POST", &cancel, Some(json!({"message_id": "42"}))).await;
    assert_eq!(
        (status, &none["outcome"]),
        (StatusCode::OK, &json!("not_waiting")),
        "{none}"
    );
    let (status, _) = call(&app, "POST", &cancel, Some(json!({"message_id": "x"}))).await;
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
