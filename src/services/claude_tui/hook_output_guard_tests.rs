use std::path::{Path, PathBuf};

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::hook_output_guard::{
    HookOutputGuardError, inspect_claude_hook_output, inspect_claude_transcript,
};
use super::hook_registry::RegistryKey;
use super::hook_relay::{should_wait_for_stop_response, stop_stdout_from_receiver_response};
use super::hook_server::{HookEventKind, HookServerState, hook_receiver_router_with_state};
use crate::services::provider_output_guard::{ProviderOutputKind, ProviderOutputVerdict};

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
        inspect_claude_transcript(&transcript, &root)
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
        inspect_claude_transcript(&outside, &root),
        Err(HookOutputGuardError::OutsideProjectsRoot)
    );
}

#[cfg(unix)]
#[test]
fn invariant_4371_hook_rejects_symlink_escape() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("projects");
    let project = root.join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let outside = temp.path().join("outside.jsonl");
    std::fs::write(&outside, assistant("clean").to_string()).expect("outside transcript");
    let escape = project.join("escape.jsonl");
    symlink(&outside, &escape).expect("symlink");

    assert_eq!(
        inspect_claude_transcript(&escape, &root),
        Err(HookOutputGuardError::OutsideProjectsRoot)
    );
}

#[test]
fn invariant_4371_hook_errors_fail_without_exposing_path_or_content() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("projects");
    std::fs::create_dir_all(&root).expect("projects root");
    let malformed = root.join("malformed.jsonl");
    std::fs::write(&malformed, "not-json\n").expect("malformed transcript");

    let error = inspect_claude_transcript(&malformed, &root).unwrap_err();
    assert_eq!(error, HookOutputGuardError::MalformedJsonl);
    let rendered = error.as_str();
    assert!(!rendered.contains("malformed.jsonl"));
    assert!(!rendered.contains("not-json"));
}

