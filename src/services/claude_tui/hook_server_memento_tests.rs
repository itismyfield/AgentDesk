use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::hook_relay::stop_stdout_from_receiver_response;
use super::hook_server::{HookEventKind, HookServerState, hook_receiver_router_with_state};

async fn response_json(response: axum::response::Response) -> Value {
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read response body");
    serde_json::from_slice(&bytes).expect("json response")
}

#[tokio::test]
async fn stop_after_unsubmitted_memento_recall_does_not_hold_or_block_turn() {
    let state = HookServerState::new();
    let mut rx = state.subscribe();
    let app = hook_receiver_router_with_state(state);

    let recall = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/hooks/claude/PostToolUse?session_id=sess-unsubmitted")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "tool_name": "mcp__memento__recall",
                        "tool_response": {"_meta":{"searchEventId":"44"}}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(recall.status(), StatusCode::ACCEPTED);
    assert_eq!(rx.try_recv().unwrap().kind, HookEventKind::PostToolUse);

    let stop = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/hooks/claude/Stop?session_id=sess-unsubmitted")
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stop.status(), StatusCode::ACCEPTED);
    let stop_body = response_json(stop).await;
    assert!(stop_body.get("memento_tool_feedback_flush").is_none());
    assert!(stop_body.get("decision").is_none());
    assert_eq!(rx.try_recv().unwrap().kind, HookEventKind::Stop);

    let stdout: Value = serde_json::from_str(&stop_stdout_from_receiver_response(
        "claude", "Stop", &stop_body,
    ))
    .unwrap();
    assert_eq!(stdout, json!({"suppressOutput": true}));

    let next_prompt = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/hooks/claude/UserPromptSubmit?session_id=sess-unsubmitted")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"prompt":"next turn"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(next_prompt.status(), StatusCode::ACCEPTED);
    let prompt_body = response_json(next_prompt).await;
    assert!(prompt_body.get("memento_tool_feedback_flush").is_none());
    assert!(prompt_body.get("decision").is_none());
}
