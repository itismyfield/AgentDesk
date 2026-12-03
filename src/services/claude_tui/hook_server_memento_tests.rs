use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::hook_server::{HookServerState, hook_receiver_router_with_state};

async fn response_json(response: axum::response::Response) -> Value {
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read response body");
    serde_json::from_slice(&bytes).expect("json response")
}

#[tokio::test]
async fn first_stop_then_next_prompt_retries_once_and_records_terminal_drop() {
    let state = HookServerState::new();
    let app = hook_receiver_router_with_state(state);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/hooks/claude/PostToolUse?session_id=sess-pending")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "tool_name": "mcp__memento__context",
                        "tool_response": {"_meta":{"searchEventId":"44"}}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/hooks/claude/Stop?session_id=sess-pending")
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response_json(response).await;
    let flush = &body["memento_tool_feedback_flush"];
    assert_eq!(flush["search_event_ids"], json!(["44"]));
    assert!(
        flush["additional_context"]
            .as_str()
            .unwrap()
            .contains("[44]")
    );

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/hooks/claude/UserPromptSubmit?session_id=sess-pending")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"prompt":"next turn"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response_json(response).await;
    assert_eq!(
        body["memento_tool_feedback_flush"]["search_event_ids"],
        json!(["44"])
    );

    let before = crate::services::memory::memento_call_metrics_snapshot(24 * 7)
        ["searchObservability"]["feedback_counts_by_trigger_type"]
        ["unsubmitted_stop_flush"]
        .as_u64()
        .unwrap_or(0);
    let response = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/hooks/claude/Stop?session_id=sess-pending")
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response_json(response).await;
    assert!(body.get("memento_tool_feedback_flush").is_none());
    let after = crate::services::memory::memento_call_metrics_snapshot(24 * 7)
        ["searchObservability"]["feedback_counts_by_trigger_type"]
        ["unsubmitted_stop_flush"]
        .as_u64()
        .unwrap_or(0);
    assert!(after >= before.saturating_add(1));
}

#[tokio::test]
async fn stop_hook_active_suppresses_memento_flush() {
    let state = HookServerState::new();
    let app = hook_receiver_router_with_state(state);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/hooks/claude/PostToolUse?session_id=sess-active")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "tool_name": "mcp__memento__recall",
                        "tool_response": {"_meta":{"searchEventId":"45"}}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/hooks/claude/Stop?session_id=sess-active")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"stop_hook_active":true}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response_json(response).await;

    assert!(body.get("memento_tool_feedback_flush").is_none());

    let response = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/hooks/claude/Stop?session_id=sess-active")
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = response_json(response).await;
    assert_eq!(
        body["memento_tool_feedback_flush"]["search_event_ids"],
        json!(["45"])
    );
}
