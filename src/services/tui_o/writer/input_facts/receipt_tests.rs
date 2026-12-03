//! What a queued input's receipt and a close leave for the carried-turn close to read.

use std::io::Write;

use serde_json::{Value, json};

use super::*;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::shadow::capture::file_identity;

fn reader(root: &tempfile::TempDir) -> (std::path::PathBuf, InputFacts) {
    let path = root.path().join("parent.jsonl");
    std::fs::write(&path, "").unwrap();
    let (dev, ino) = file_identity(&std::fs::metadata(&path).unwrap());
    let binding = SourceBinding {
        channel_id: 7_533_001,
        provider: ShadowProvider::Claude,
        source: SourceId {
            session_id: "parent".into(),
            path: path.clone(),
            dev,
            ino,
        },
    };
    (path.clone(), InputFacts::open(binding).unwrap())
}

fn append(path: &std::path::Path, records: &[Value]) {
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    for record in records {
        writeln!(file, "{record}").unwrap();
    }
}

fn user(id: &str, text: &str) -> Value {
    json!({"type":"user", "uuid":id, "message":{"content":text}})
}

fn idle() -> Value {
    json!({"type":"system", "subtype":"turn_duration"})
}

fn enqueue(text: &str) -> Value {
    json!({"type":"queue-operation", "operation":"enqueue", "content":text})
}

fn queued_command(text: &str) -> Value {
    json!({"type":"attachment", "attachment":{"type":"queued_command", "prompt":text,
        "commandMode":"prompt", "origin":{"kind":"human"}, "humanTurn":true}})
}

fn assistant(text: &str) -> Value {
    json!({"type":"assistant", "uuid":"u-answer", "apiBlockIndex":0,
        "message":{"id":"answer", "content":[{"type":"text","text":text}]}})
}

/// An input queued while a turn runs and not taken by it is still owed after that turn closes.
#[test]
fn an_enqueue_inside_a_turn_stays_pending_past_its_close() {
    let root = tempfile::tempdir().unwrap();
    let (path, mut facts) = reader(&root);
    append(&path, &[user("a", "first"), enqueue("later"), idle()]);
    assert_eq!(facts.poll(u64::MAX).unwrap().state, TurnState::Idle);
    assert!(facts.pending_receipt());
}

fn queue(operation: &str, content: Option<&str>, reason: Option<&str>) -> Value {
    let mut record = json!({"type":"queue-operation", "operation":operation});
    if let Some(content) = content {
        record["content"] = json!(content);
    }
    if let Some(reason) = reason {
        record["reason"] = json!(reason);
    }
    record
}

fn notification(body: &str) -> Value {
    json!({"type":"attachment", "attachment":{"type":"queued_command", "prompt":body,
        "commandMode":"task-notification", "origin":{"kind":"task-notification"}}})
}
