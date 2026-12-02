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

/// The session's own header followed by `lines`.
fn after_meta(lines: &[&String]) -> Vec<String> {
    std::iter::once(meta("parent"))
        .chain(lines.iter().map(|line| (*line).clone()))
        .collect()
}

fn edited(line: &str, edit: impl FnOnce(&mut Value)) -> String {
    let mut value: Value = serde_json::from_str(line).unwrap();
    edit(&mut value);
    value.to_string()
}

fn eligible_prompt_end(lines: &[String]) -> Option<u64> {
    match judge(&rollout(lines, "").source) {
        Verdict::Eligible(prefix) => prefix.prompt_end,
        other => panic!("expected eligible, got {other:?}"),
    }
}

/// The AGENTS.md instructions Codex writes with its environment as one user record before the
/// prompt are not that prompt either.
#[test]
fn the_agents_md_record_codex_writes_before_the_prompt_is_not_a_prompt() {
    let c = captured();
    let agents = json!({"type":"response_item","payload":{"type":"message","role":"user",
        "content":[
            {"type":"input_text","text":"# AGENTS.md instructions\n\n<INSTRUCTIONS>\ndummy rule\n</INSTRUCTIONS>"},
            {"type":"input_text","text":"<environment_context>\n  <cwd>/tmp</cwd>\n</environment_context>"}
        ],
        "internal_chat_message_metadata_passthrough":{
            "content_item_kinds":["agents_md.instructions","environments.environment_context"]
        }}})
    .to_string();
    let lines = after_meta(&[&c[1], &agents, &c[2], &c[3], &c[4]]);
    let prompt_end = lines[..5].iter().map(|line| line.len() as u64 + 1).sum();
    assert_eq!(eligible_prompt_end(&lines), Some(prompt_end));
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

fn with_text(line: &str, text: &str) -> String {
    edited(line, |record| match record["payload"]["type"].as_str() {
        Some("item_completed") => record["payload"]["item"]["content"][0]["text"] = text.into(),
        _ => record["payload"]["content"][0]["text"] = text.into(),
    })
}

#[path = "buffered_tests.rs"]
mod buffered_tests;
