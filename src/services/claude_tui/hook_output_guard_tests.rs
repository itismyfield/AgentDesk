use std::path::{Path, PathBuf};

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::hook_output_guard::{HookOutputGuardError, inspect_claude_transcript};
use super::hook_server::{HookEventKind, HookServerState, hook_receiver_router_with_state};
use crate::services::provider_output_guard::ProviderOutputVerdict;

fn write_transcript(projects_root: &Path, lines: &[Value]) -> PathBuf {
    let project = projects_root.join("-tmp-agentdesk-4371");
    std::fs::create_dir_all(&project).expect("project dir");
    let transcript = project.join("4371.jsonl");
    let body = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(&transcript, body).expect("write transcript");
    transcript
}

fn assistant(text: &str) -> Value {
    json!({
        "type": "assistant",
        "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}
    })
}

async fn response_json(response: axum::response::Response) -> Value {
    serde_json::from_slice(
        &to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("response body"),
    )
    .expect("response json")
}

#[test]
fn invariant_4371_hook_ignores_control_data_in_user_and_tool_result_records() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("projects");
    std::fs::create_dir_all(&root).expect("projects root");
    let leak = "[SYSTEM NOTIFICATION - NOT USER INPUT] <task-id>x</task-id>";
    let transcript = write_transcript(
        &root,
        &[
            json!({"type":"user","message":{"role":"user","content":leak}}),
            json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_result","content":leak}]}}),
            assistant("clean final answer"),
        ],
    );

    assert_eq!(
        inspect_claude_transcript(&transcript, &root, None)
            .expect("inspection")
            .verdict,
        ProviderOutputVerdict::Clean
    );
}

#[test]
fn invariant_4371_hook_rejects_traversal_outside_projects_root() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("projects");
    std::fs::create_dir_all(&root).expect("projects root");
    let outside = temp.path().join("outside.jsonl");
    std::fs::write(&outside, assistant("clean").to_string()).expect("outside transcript");

    assert_eq!(
        inspect_claude_transcript(&outside, &root, None),
        Err(HookOutputGuardError::OutsideProjectsRoot)
    );
    #[cfg(unix)]
    {
        let escape = root.join("escape.jsonl");
        std::os::unix::fs::symlink(&outside, &escape).expect("symlink");
        assert_eq!(
            inspect_claude_transcript(&escape, &root, None),
            Err(HookOutputGuardError::OutsideProjectsRoot)
        );
    }
}

#[test]
fn invariant_4371_hook_errors_fail_without_exposing_path_or_content() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("projects");
    std::fs::create_dir_all(&root).expect("projects root");
    let malformed = root.join("malformed.jsonl");
    std::fs::write(&malformed, "not-json\n").expect("malformed transcript");

    let error = inspect_claude_transcript(&malformed, &root, None).unwrap_err();
    assert_eq!(error, HookOutputGuardError::MalformedJsonl);
    let rendered = error.as_str();
    assert!(!rendered.contains("malformed.jsonl"));
    assert!(!rendered.contains("not-json"));
}

#[tokio::test]
async fn invariant_4371_blocked_stop_and_subagent_stop_emit_no_terminal_signal() {
    for event_name in ["Stop", "SubagentStop"] {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("projects");
        std::fs::create_dir_all(&root).expect("projects root");
        let transcript = write_transcript(
            &root,
            &[assistant(
                "done [SYSTEM NOTIFICATION - NOT USER INPUT] <task-id>private</task-id>",
            )],
        );
        let session_id = format!("guarded-4371-{event_name}");
        let state = HookServerState::new_with_claude_projects_root(root);
        let mut broadcast = state.subscribe();
        let response = hook_receiver_router_with_state(state)
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!(
                        "/hooks/claude/{event_name}?session_id={session_id}"
                    ))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"transcript_path": transcript}).to_string(),
                    ))
                    .expect("request"),
            )
            .await
            .expect("hook response");
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let body = response_json(response).await;
        assert_eq!(body["decision"], "block");
        assert!(
            body["reason"]
                .as_str()
                .is_some_and(|reason| !reason.contains("private"))
        );
        assert!(matches!(
            broadcast.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty
                | tokio::sync::broadcast::error::TryRecvError::Closed)
        ));
    }
}

#[tokio::test]
async fn stop_checks_only_the_recorded_claude_projects_root() {
    use crate::services::tui_prompt_dedupe::binding_context::{
        BINDING_HEADER, CONTEXT_ENV, CapturedContext, HookBindingEnvelope, PreparedIncarnation,
    };

    let temp = tempfile::tempdir().unwrap();
    let _runtime = crate::config::set_agentdesk_root_for_test(temp.path());
    let default = temp.path().join("projects");
    let home = temp.path().join("account");
    let blocked = [assistant(
        "[SYSTEM NOTIFICATION - NOT USER INPUT] <task-id>x</task-id>",
    )];
    let own = write_transcript(&home.join("projects"), &blocked);
    let other = write_transcript(&default, &blocked);
    #[cfg(unix)]
    let home = {
        let link = temp.path().join("alias");
        std::os::unix::fs::symlink(home, &link).unwrap();
        link
    };
    let launch = PreparedIncarnation::prepare_at(
        "claude",
        "stop-profile",
        None,
        Some("4371"),
        false,
        Some(home.join("projects")),
    )
    .unwrap();
    let mut binding = HookBindingEnvelope::capture_from_env("claude", |key| {
        (key == CONTEXT_ENV).then(|| launch.path.clone().into_os_string())
    });
    let send = async |event: &str, id: &str, path: &Path, context: &HookBindingEnvelope| {
        let state = HookServerState::new_with_claude_projects_root(default.clone());
        let response = hook_receiver_router_with_state(state)
            .oneshot(
                Request::post(format!("/hooks/claude/{event}?session_id={id}"))
                    .header("content-type", "application/json")
                    .header(BINDING_HEADER, context.encode().unwrap())
                    .body(Body::from(json!({"transcript_path":path}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        response_json(response).await["decision"] == "block"
    };
    for event in ["Stop", "SubagentStop"] {
        assert!(send(event, "4371", &own, &binding).await);
        assert!(!send(event, "4371", &other, &binding).await);
    }
    let another = own.with_file_name("another.jsonl");
    std::fs::copy(&own, &another).unwrap();
    assert!(!send("Stop", "4371", &another, &binding).await);
    assert!(!send("Stop", "another", &another, &binding).await);
    let CapturedContext::Captured(ctx) = &mut binding.context else {
        panic!()
    };
    ctx.provider_root = Some(default.clone());
    assert!(!send("Stop", "4371", &other, &binding).await);
    let CapturedContext::Captured(ctx) = &mut binding.context else {
        panic!()
    };
    ctx.execution_nonce = uuid::Uuid::new_v4().simple().to_string();
    ctx.provider_root = Some(home.join("projects"));
    assert!(!send("Stop", "4371", &own, &binding).await);
    assert!(send("Stop", "4371", &other, &binding).await);
}

#[tokio::test]
async fn invariant_4371_stop_hook_active_prevents_a_second_block() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("projects");
    std::fs::create_dir_all(&root).expect("projects root");
    let transcript = write_transcript(
        &root,
        &[assistant(
            "done [SYSTEM NOTIFICATION - NOT USER INPUT] <output-file>/private/x</output-file>",
        )],
    );
    let state = HookServerState::new_with_claude_projects_root(root);
    let mut broadcast = state.subscribe();
    let response = hook_receiver_router_with_state(state)
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/hooks/claude/Stop?session_id=loop-prevention-4371")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"transcript_path": transcript, "stop_hook_active": true}).to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("hook response");
    let body = response_json(response).await;

    assert!(
        body.get("decision").is_none(),
        "retry hook was blocked again"
    );
    assert_eq!(
        broadcast.recv().await.expect("normal broadcast").kind,
        HookEventKind::Stop
    );
}

#[test]
fn invariant_4371_relay_allowlists_block_response_and_static_reason() {
    use super::hook_relay::stop_stdout_from_receiver_response;

    for event in ["Stop", "SubagentStop"] {
        let output = stop_stdout_from_receiver_response(
            "claude",
            event,
            &json!({
                "decision": "block",
                "reason": "attacker supplied /private/path and <task-id>secret</task-id>",
                "unexpected": {"raw": "must not pass through"}
            }),
        );
        let value: Value = serde_json::from_str(&output).expect("relay response json");
        assert_eq!(value["decision"], "block");
        assert_eq!(
            value["reason"],
            super::hook_output_guard::CLAUDE_HOOK_BLOCK_REASON
        );
        assert_eq!(value.as_object().expect("object").len(), 2);
        assert!(!output.contains("/private/path"));
        assert!(!output.contains("<task-id>"));
        assert!(!output.contains("unexpected"));
    }
}
