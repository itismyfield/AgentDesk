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

#[test]
fn a_reasoning_summary_leaves_the_rollout_eligible() {
    let c = captured();
    let thought = json!({"type":"response_item","payload":{"type":"reasoning","id":"rs_1",
        "summary":[{"type":"summary_text","text":"첫 생각"}]}})
    .to_string();
    let mut lines = after_meta(&[&c[1], &c[2], &c[3], &c[4]]);
    let prompt_end = eligible_prompt_end(&lines);
    assert!(prompt_end.is_some());
    lines.push(thought);
    assert_eq!(eligible_prompt_end(&lines), prompt_end);
}

#[test]
fn an_answered_rollout_whose_turn_is_still_open_is_refused() {
    let c = captured();
    let answered = after_meta(&[&c[1], &c[2], &c[3], &c[4], &c[8]]);
    let verdict = judge(&rollout(&answered, "").source);
    assert!(matches!(verdict, Verdict::Refuse(_)), "{verdict:?}");
}
