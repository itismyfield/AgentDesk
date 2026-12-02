use std::io::Write;

use serde_json::{Value, json};

use super::*;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::shadow::capture::file_identity;

pub(super) fn bind(path: &std::path::Path, provider: ShadowProvider) -> SourceBinding {
    let (dev, ino) = file_identity(&std::fs::metadata(path).unwrap());
    let session_id = "parent".into();
    let source = SourceId {
        session_id,
        path: path.into(),
        dev,
        ino,
    };
    SourceBinding {
        channel_id: 61,
        provider,
        source,
    }
}

pub(super) fn lines(path: &std::path::Path, lines: &[String]) {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    for line in lines {
        writeln!(file, "{line}").unwrap();
    }
}

pub(super) fn header(root: &std::path::Path) -> String {
    json!({"type":"session_meta","payload":{"id":"parent","cwd":root,"source":"cli","originator":"codex-tui"}}).to_string()
}

pub(super) fn event(kind: &str, id: &str) -> String {
    json!({"type":"event_msg","payload":{"type":kind,"turn_id":id}}).to_string()
}

/// A JSON record whose output block O cannot type; the reader may resume after it.
pub(super) fn blocked() -> String {
    json!({"type":"response_item","payload":{"type":"unknown_item","id":"x"}}).to_string()
}

fn assistant(id: &str) -> String {
    json!({"type":"response_item","payload":{"type":"message","role":"assistant","id":id,"content":[{"type":"output_text","text":"done"}]}}).to_string()
}

/// A record cut short; it could have been any record, an opener included.
fn broken(kind: &str, id: &str) -> String {
    let full = event(kind, id);
    full[..full.len() - 3].to_string()
}

fn open_turn(id: &str) -> TurnState {
    TurnState::Open {
        native_turn_id: Some(id.into()),
    }
}

/// Reads to the end in `budget`-byte polls, resuming past each typed `Blocked` record.
fn replay(binding: &SourceBinding, budget: u64) -> Result<(TurnState, bool), String> {
    let len = std::fs::metadata(&binding.source.path).unwrap().len();
    let mut facts = InputFacts::open(binding.clone())?;
    loop {
        match facts.poll(budget) {
            Ok(fact) if fact.through == len => return Ok((fact.state, facts.awaiting_boundary())),
            Ok(_) => {}
            Err(error) => {
                let resume = facts.resume_point().cloned().ok_or(error)?;
                facts = InputFacts::resume(binding.clone(), &resume)?;
            }
        }
    }
}

/// Every split of the same bytes, one batch or one byte per poll, reaches the same state.
fn replay_all(binding: &SourceBinding) -> Result<(TurnState, bool), String> {
    let whole = replay(binding, u64::MAX);
    assert_eq!(replay(binding, 1), whole);
    whole
}

#[test]
fn compact_summary_does_not_replace_a_resumed_readers_carried_state() {
    for closed in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("parent.jsonl");
        let mut records = vec![
            json!({"type":"user", "uuid":"original", "message":{"content":"request"}}).to_string(),
        ];
        if closed {
            records.push(json!({"type":"system", "subtype":"turn_duration"}).to_string());
        }
        records.push(json!({"type":"user", "uuid":"blocked", "message":{"content":[{"type":"tool_result", "content":"unkeyed"}]}}).to_string());
        lines(&path, &records);
        let binding = bind(&path, ShadowProvider::Claude);
        let mut facts = InputFacts::open(binding.clone()).unwrap();
        assert!(facts.poll(u64::MAX).is_err());
        let resume = facts.resume_point().unwrap().clone();
        let expected = if closed {
            TurnState::Idle
        } else {
            open_turn("original")
        };
        assert_eq!(resume.carried, expected);
        lines(
            &path,
            &[
                json!({"type":"user", "uuid":"summary", "isCompactSummary":true,
            "message":{"content":"compacted context"}})
                .to_string(),
            ],
        );
        let mut facts = InputFacts::resume(binding, &resume).unwrap();
        assert_eq!(facts.poll(u64::MAX).unwrap().state, TurnState::Unknown);
        assert!(facts.awaiting_boundary());
        assert_eq!(facts.carried, expected);
        lines(
            &path,
            &[json!({"type":"system", "subtype":"turn_duration"}).to_string()],
        );
        assert_eq!(facts.poll(u64::MAX).unwrap().state, TurnState::Idle);
        assert!(!facts.awaiting_boundary());
    }
}
