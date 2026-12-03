//! Proof of the stored response prefix against the selected native rollout turn.

use std::io::BufRead;
use std::path::Path;

use serde_json::{Value, json};

use crate::services::agent_protocol::StreamMessage;

#[path = "legacy_restart_replay/proof_tests.rs"]
mod proof;
use proof::{ProofRequest, prove};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoordinateHold {
    AwaitEvidence(&'static str),
    NeedsEvidence(&'static str),
}

fn session_meta(id: &str) -> Value {
    json!({"type": "session_meta", "payload": {"id": id}})
}
fn task_started(turn: &str) -> Value {
    json!({"type": "event_msg", "payload": {"type": "task_started", "turn_id": turn}})
}
fn turn_context(turn: &str) -> Value {
    json!({"type": "turn_context", "payload": {"turn_id": turn}})
}
fn user(text: &str) -> Value {
    json!({"type": "response_item", "payload": {"type": "message", "role": "user",
        "content": [{"type": "input_text", "text": text}]}})
}
fn assistant(text: &str) -> Value {
    json!({"type": "response_item", "payload": {"type": "message", "role": "assistant",
        "content": [{"type": "output_text", "text": text}]}})
}
fn task_complete(turn: &str) -> Value {
    json!({"type": "event_msg", "payload": {"type": "task_complete", "turn_id": turn}})
}

/// OLD turn, then the current native turn's prompt, FROZEN, BODY, TAIL and its terminal.
fn restart_rollout() -> Vec<Value> {
    vec![
        session_meta("s1"),
        task_started("old"),
        user("prompt"),
        assistant("OLD\n"),
        task_complete("old"),
        task_started("cur"),
        turn_context("cur"),
        user("prompt"),
        assistant("FROZEN\n"),
        assistant("BODY 가나다\n"),
        assistant("TAIL\n"),
        task_complete("cur"),
    ]
}

fn write_records(path: &Path, records: &[Value]) -> Vec<u64> {
    let mut text = String::new();
    let mut ends = Vec::new();
    for record in records {
        text.push_str(&format!("{record}\n"));
        ends.push(text.len() as u64);
    }
    std::fs::write(path, text).unwrap();
    ends
}

fn request<'a>(path: &'a Path, composed: &'a str) -> ProofRequest<'a> {
    ProofRequest {
        raw_path: path,
        session_id: Some("s1"),
        native_turn_id: Some("cur"),
        composed,
    }
}

#[cfg(unix)]
#[test]
fn proof_aligns_the_stored_prefix_in_the_selected_native_turn_and_hands_over_the_reader() {
    let dir = tempfile::tempdir().unwrap();
    let raw = dir.path().join("rollout.jsonl");
    let ends = write_records(&raw, &restart_rollout());

    let mut plan = prove(&request(&raw, "FROZEN\nBODY 가나다\n")).expect("aligned");
    assert_eq!(
        plan.witness.turn_start, ends[4],
        "the selected turn opens at its own task_started"
    );
    assert_eq!(
        plan.witness.prefix_record_end, ends[9],
        "the BODY record crosses the prefix"
    );
    assert_eq!(plan.witness.native_turn_id, "cur");
    assert_eq!(plan.residual_text, "");
    assert!(plan.residual_messages.is_empty());
    let mut next = String::new();
    plan.reader.read_line(&mut next).unwrap();
    let tail = serde_json::from_str::<Value>(&next).unwrap();
    assert_eq!(tail, assistant("TAIL\n"));
    assert!(
        matches!(plan.decoder.decode(&tail).as_deref(), Some([StreamMessage::Text { content }]) if content == "TAIL\n"),
        "the handed-over decoder continues the same turn without a message-boundary reset"
    );

    // A boundary inside a Text event splits at the UTF-8 boundary and keeps the rest.
    let plan = prove(&request(&raw, "FROZEN\nBODY 가")).expect("aligned inside a text event");
    assert_eq!(plan.witness.prefix_record_end, ends[9]);
    assert_eq!(plan.residual_text, "나다\n");
}
