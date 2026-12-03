//! HTTP contract of `/api/release-notes` (#8602) against a throwaway PG database.

use super::*;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, header},
};
use std::sync::Arc;
use tower::ServiceExt;

const TOKEN: &str = "release-notes-test-token";

fn app(pool: Option<sqlx::PgPool>) -> Router {
    let mut config = crate::config::Config::default();
    config.server.auth_token = Some(TOKEN.into());
    let engine = crate::ke_engine_test_host::policy_engine(&config).expect("test engine");
    let broadcast_tx = crate::eventbus::new_broadcast();
    let state = AppState {
        pg_pool: pool,
        engine,
        config: Arc::new(config),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: None,
        cluster_instance_id: None,
    };
    super::super::domains::admin::router(state.clone()).with_state(state)
}

async fn send(
    app: &Router,
    method: Method,
    path: &str,
    body: Option<String>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
    if body.is_some() {
        request = request.header(header::CONTENT_TYPE, "application/json");
    }
    let body = body.map(Body::from).unwrap_or_else(Body::empty);
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn note(start: &str, end: &str, title: &str) -> String {
    json!({
        "period_start": start,
        "period_end": end,
        "title": title,
        "messages": [{"beginRendering": {"surfaceId": "main"}}],
        "data_model": {"deploys": 3},
    })
    .to_string()
}

async fn put(app: &Router, body: String) -> (StatusCode, Value) {
    send(app, Method::PUT, "/release-notes", Some(body)).await
}

async fn listed_titles(app: &Router) -> Vec<String> {
    let (status, body) = send(app, Method::GET, "/release-notes", None).await;
    assert_eq!(status, StatusCode::OK);
    let notes = body["notes"].as_array().unwrap();
    notes
        .iter()
        .map(|n| n["title"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn release_notes_put_replace_list_get_and_retention_pg() {
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let app = app(Some(pool.clone()));

    // Upload, then the same period again: the second PUT replaces the first.
    let (status, first) = put(&app, note("2026-12-01", "2026-12-02", "first")).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["replaced"], json!(false));
    let second = json!({"period_start": "2026-12-01", "period_end": "2026-12-02",
        "title": "second", "messages": [{"surfaceUpdate": {"surfaceId": "main"}}],
        "data_model": {"deploys": 5}});
    let (status, replaced) = put(&app, second.to_string()).await;
    assert_eq!(status, StatusCode::OK, "{replaced}");
    assert_eq!(replaced["replaced"], json!(true));
    assert_eq!(replaced["id"], first["id"]);
    assert!(replaced.get("messages").is_none(), "PUT answers a summary");

    // The list is ordered by period_end, newest first.
    put(&app, note("2026-12-02", "2026-12-03", "newest")).await;
    put(&app, note("2026-11-29", "2026-11-30", "oldest")).await;
    assert_eq!(listed_titles(&app).await, ["newest", "second", "oldest"]);

    // One issue in full; unknown ids are 404.
    let path = format!("/release-notes/{}", first["id"]);
    let (status, full) = send(&app, Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(full["title"], json!("second"));
    assert_eq!(full["period_start"], json!("2026-12-01"));
    assert_eq!(full["messages"], second["messages"]);
    assert_eq!(full["data_model"], json!({"deploys": 5}));
    for missing in ["/release-notes/999999", "/release-notes/not-a-number"] {
        assert_eq!(
            send(&app, Method::GET, missing, None).await.0,
            StatusCode::NOT_FOUND
        );
    }

    // An issue last written 8 days ago is hidden from reads before any PUT ...
    sqlx::query(
        "UPDATE release_notes SET updated_at = NOW() - INTERVAL '8 days' WHERE title = 'oldest'",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (oldest_id,): (i64,) =
        sqlx::query_as("SELECT id FROM release_notes WHERE title = 'oldest'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(listed_titles(&app).await, ["newest", "second"]);
    let oldest = format!("/release-notes/{oldest_id}");
    assert_eq!(
        send(&app, Method::GET, &oldest, None).await.0,
        StatusCode::NOT_FOUND
    );

    // ... and the next PUT deletes it.
    let (status, body) = put(&app, note("2026-12-03", "2026-12-03", "today")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["expired_deleted"], json!(1));
    let (left,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM release_notes WHERE title = 'oldest'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(left, 0);
    drop(pool);
    fixture.drop().await;
}

#[tokio::test]
async fn release_notes_put_rejects_bad_bodies_before_storage() {
    let app = app(None);
    let filler = "x".repeat(BODY_LIMIT_BYTES);
    let oversized = note("2026-12-01", "2026-12-02", &filler);
    let (status, body) = put(&app, oversized).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    assert_eq!(body["context"]["limit_bytes"], json!(BODY_LIMIT_BYTES));

    let body = |messages: Value, data_model: Value| {
        json!({"period_start": "2026-12-01", "period_end": "2026-12-02",
            "title": "t", "messages": messages, "data_model": data_model})
        .to_string()
    };
    // Ten bytes but not YYYY-MM-DD: chrono alone accepts a short field and a leading space.
    for bad in [
        note("2026-12-1", "2026-12-02", "t"),
        note("2026-1- 02", "2026-01-03", "t"),
        note("2026-01-02", "2026- 1-03", "t"),
        note("2026-12-03", "2026-12-02", "t"),
        body(json!({}), json!({})),
        body(json!([]), json!([])),
    ] {
        assert_eq!(
            put(&app, bad.clone()).await.0,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
}
