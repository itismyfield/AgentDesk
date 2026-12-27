use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::services::claude_tui::transcript_tail::claude_transcript_path_candidates;

fn fixture_path(name: &str) -> PathBuf {
    Path::new(crate::runtime_layout::REPO_ROOT)
        .join("tests/fixtures/hook_payload")
        .join(name)
}

fn load(name: &str) -> Value {
    let path = fixture_path(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|found| !found.is_empty())
        .unwrap_or_else(|| panic!("missing string `{key}` in {value}"))
}

fn runs(fixture: &Value) -> &[Value] {
    fixture["runs"].as_array().expect("runs array")
}

fn events<'a>(fixture: &'a Value, run: &str) -> &'a [Value] {
    runs(fixture)
        .iter()
        .find(|entry| entry["name"] == run)
        .and_then(|entry| entry["events"].as_array())
        .unwrap_or_else(|| panic!("missing run {run}"))
}

#[test]
fn claude_hook_payloads_name_the_transcript_agentdesk_derives_for_the_session() {
    let fixture = load("claude-2.1.283.json");
    assert_eq!(fixture["activation"]["settings_flag_hooks_fire"], true);
    assert_eq!(fixture["activation"]["trust_dialog_shown"], false);
    let mut checked = 0;
    for run in runs(&fixture) {
        for event in run["events"].as_array().expect("events") {
            let payload = &event["payload"];
            let session_id = text(payload, "session_id");
            let transcript = PathBuf::from(text(payload, "transcript_path"));
            let claude_home = transcript.ancestors().nth(3).expect("claude home");
            let candidates = claude_transcript_path_candidates(
                Path::new(text(payload, "cwd")),
                session_id,
                Some(claude_home),
            )
            .expect("candidates");
            assert!(
                candidates.contains(&transcript),
                "{} is not among {candidates:?}",
                transcript.display()
            );
            assert_eq!(event["env_session_id"], payload["session_id"]);
            if event["event"] == "SubagentStop" {
                let parent_stem = transcript.with_extension("");
                let child = PathBuf::from(text(payload, "agent_transcript_path"));
                assert!(
                    child.starts_with(parent_stem.join("subagents")),
                    "{child:?}"
                );
            }
            checked += 1;
        }
    }
    assert_eq!(checked, 24, "captured Claude hook events");
}
