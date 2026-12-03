use std::path::Path;

use serde_json::{Value, json};

use super::{Verdict, judge};
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::shadow::binding_reader::source_id_for;

/// The captured model turn, one record per line, without a session_meta of its own.
fn captured() -> Vec<String> {
    let dir = Path::new(crate::runtime_layout::REPO_ROOT).join("tests/fixtures/codex_busy_inject");
    let text = std::fs::read_to_string(dir.join("model_turn.jsonl")).unwrap();
    text.lines().map(str::to_owned).collect()
}

fn meta(id: &str) -> String {
    json!({"type":"session_meta","payload":{"id":id,"cwd":"/tmp","source":"cli"}}).to_string()
}

struct Rollout {
    _dir: tempfile::TempDir,
    source: SourceId,
}

/// A rollout of `lines` written as given, then `tail` with no newline added.
fn rollout(lines: &[String], tail: &str) -> Rollout {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-takeover.jsonl");
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(&path, text + tail).unwrap();
    let source = source_id_for("parent", &path).unwrap();
    Rollout { _dir: dir, source }
}

fn edited(line: &str, edit: impl FnOnce(&mut Value)) -> String {
    let mut value: Value = serde_json::from_str(line).unwrap();
    edit(&mut value);
    value.to_string()
}

const CAPTURED_SESSION: &str = "01a0e15a-0000-7000-8000-000000000001";

/// A TUI rollout as Codex 0.147 wrote it from its session_meta to the first prompt's mirror,
/// with identifiers, paths and texts replaced.
fn captured_prefix() -> Vec<String> {
    let dir = Path::new(crate::runtime_layout::REPO_ROOT).join("tests/fixtures/codex_busy_inject");
    let text = std::fs::read_to_string(dir.join("takeover_prefix.jsonl")).unwrap();
    text.lines().map(str::to_owned).collect()
}

fn captured_rollout(lines: &[String]) -> Rollout {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-captured.jsonl");
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(&path, text).unwrap();
    let source = source_id_for(CAPTURED_SESSION, &path).unwrap();
    Rollout { _dir: dir, source }
}

/// Every record boundary of the captured prefix is eligible, the prompt boundary named once the
/// prompt is written; its environment item is not that prompt.
#[test]
fn a_captured_rollout_is_eligible_through_its_first_prompt_mirror() {
    let lines = captured_prefix();
    assert_eq!(lines.len(), 10);
    for end in 1..=lines.len() {
        let verdict = judge(&captured_rollout(&lines[..end]).source);
        let Verdict::Eligible(prefix) = verdict else {
            panic!("{end} records: {verdict:?}");
        };
        assert_eq!(prefix.prompt_end.is_some(), end > 8, "{end} records");
    }
}

#[path = "buffered_tests.rs"]
mod buffered_tests;
