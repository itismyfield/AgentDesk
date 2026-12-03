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

/// Claude's strict end names no turn, so it closes whatever was carried; a later prompt opens.
#[test]
fn an_unnamed_close_ends_the_wait_and_a_prompt_after_it_opens() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("parent.jsonl");
    let unsupported = json!({"type":"assistant","uuid":"x","apiBlockIndex":0,
        "message":{"id":"m","content":[{"type":"image"}]}});
    let end = json!({"type":"system","subtype":"turn_duration"});
    let prompt = json!({"type":"user","uuid":"next","message":{"content":"again"}});
    let first = json!({"type":"user","uuid":"a","message":{"content":"go"}});
    lines(&path, &[first.to_string(), unsupported.to_string()]);
    let binding = bind(&path, ShadowProvider::Claude);
    assert_eq!(replay_all(&binding), Ok((TurnState::Unknown, true)));
    lines(&path, &[end.to_string()]);
    assert_eq!(replay_all(&binding), Ok((TurnState::Idle, false)));
    lines(
        &path,
        &[unsupported.to_string(), end.to_string(), prompt.to_string()],
    );
    assert_eq!(replay_all(&binding), Ok((open_turn("next"), false)));
}
