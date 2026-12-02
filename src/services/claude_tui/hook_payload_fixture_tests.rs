//! Hook payload and transcript facts captured from the installed Claude and Codex
//! CLIs, checked against AgentDesk's own path, trust-hash, rollout and line parsers.

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use serde_json::Value;

use crate::services::agent_protocol::StreamMessage;
use crate::services::claude_tui::hook_bundle::{HookBundleConfig, codex_hook_state_entries};
use crate::services::claude_tui::transcript_tail::claude_transcript_path_candidates;
use crate::services::codex_tui::rollout_index::read_rollout_session_meta;
use crate::services::session_backend::{StreamLineState, process_stream_line};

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

/// Every UserPromptSubmit shares its turn key with the next Stop.
fn assert_prompt_pairs(events: &[Value], key: &str) {
    for (index, submit) in events.iter().enumerate() {
        if submit["event"] != "UserPromptSubmit" {
            continue;
        }
        let stop = events[index..]
            .iter()
            .find(|event| event["event"] == "Stop")
            .expect("UserPromptSubmit without a later Stop");
        assert_eq!(text(&stop["payload"], key), text(&submit["payload"], key));
    }
}

#[test]
fn claude_hook_payloads_name_the_transcript_agentdesk_derives_for_the_session() {
    let fixture = load("claude-2.1.283.json");
    // --settings hooks fired without a workspace trust prompt on the capture host.
    assert_eq!(fixture["activation"]["settings_flag_hooks_fire"], true);
    assert_eq!(fixture["activation"]["trust_dialog_shown"], false);
    let mut checked = 0;
    for run in runs(&fixture) {
        for event in run["events"].as_array().expect("events") {
            let payload = &event["payload"];
            let session_id = text(payload, "session_id");
            let transcript = PathBuf::from(text(payload, "transcript_path"));
            // Layout is <claude home>/projects/<encoded cwd>/<session>.jsonl.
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
                // Child events keep the parent session and path; the child file is separate.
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

#[test]
fn codex_hook_payloads_name_the_rollout_whose_session_meta_matches() {
    let fixture = load("codex-0.157.1.json");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut checked = 0;
    for (run_index, run) in runs(&fixture).iter().enumerate() {
        let expected_source = if run["mode"] == "exec" { "exec" } else { "cli" };
        let mut meta_ids = Vec::new();
        for (index, record) in run["rollout_session_meta"]
            .as_array()
            .expect("meta")
            .iter()
            .enumerate()
        {
            let path = dir
                .path()
                .join(format!("rollout-{run_index}-{index}.jsonl"));
            std::fs::write(&path, format!("{record}\n")).expect("write rollout header");
            let meta = read_rollout_session_meta(&path).expect("session_meta parses");
            assert_eq!(
                meta.source.as_ref().and_then(Value::as_str),
                Some(expected_source)
            );
            meta_ids.push(meta.id.expect("session_meta.id"));
        }
        let run_events = run["events"].as_array().expect("events");
        for event in run_events {
            let payload = &event["payload"];
            let session_id = text(payload, "session_id");
            let transcript = PathBuf::from(text(payload, "transcript_path"));
            let name = transcript
                .file_name()
                .and_then(|name| name.to_str())
                .expect("name");
            assert!(name.starts_with("rollout-"), "{name}");
            assert!(name.ends_with(&format!("-{session_id}.jsonl")), "{name}");
            assert_eq!(event["transcript_exists_at_hook"], true, "{event}");
            assert!(
                meta_ids.iter().any(|id| id == session_id),
                "{session_id} vs {meta_ids:?}"
            );
            checked += 1;
        }
        assert_prompt_pairs(run_events, "turn_id");
    }
    assert_eq!(checked, 9, "captured Codex hook events");

    let tui = events(&fixture, "tui_bypass_startup_clear");
    let sources: Vec<_> = tui
        .iter()
        .filter(|event| event["event"] == "SessionStart")
        .map(|event| {
            (
                text(&event["payload"], "source"),
                text(&event["payload"], "session_id"),
            )
        })
        .collect();
    assert_eq!(sources.len(), 2);
    assert_eq!((sources[0].0, sources[1].0), ("startup", "clear"));
    assert_ne!(sources[0].1, sources[1].1);
}

/// Codex 0.169.0: what the readiness judgment reads of a turn is in the hooks and the rollout.
#[test]
fn codex_0_169_hooks_and_rollout_records_name_the_same_turns() {
    let fixture = load("codex-0.169.0.json");
    let at = |value: &Value| -> chrono::DateTime<chrono::Utc> {
        value.as_str().expect("time").parse().expect("RFC 3339")
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let mut stops = Vec::new();
    for run in runs(&fixture) {
        let records = run["rollout_turn_records"].as_array().expect("records");
        let of = |kind: &str| -> Vec<&Value> {
            let named = records
                .iter()
                .filter(|record| record["payload"]["type"] == kind);
            named.collect()
        };
        let turns = |kind: &str| -> Vec<&str> {
            let named = of(kind).into_iter();
            named
                .map(|record| text(&record["payload"], "turn_id"))
                .collect()
        };
        let run_events = run["events"].as_array().expect("events");
        // The session header parses, and each hook names the rollout of its own session.
        let mut sessions = Vec::new();
        for (index, record) in run["rollout_session_meta"]
            .as_array()
            .expect("meta")
            .iter()
            .enumerate()
        {
            let path = dir
                .path()
                .join(format!("{}-{index}.jsonl", text(run, "name")));
            std::fs::write(&path, format!("{record}\n")).expect("write rollout header");
            let meta = read_rollout_session_meta(&path).expect("session_meta parses");
            sessions.push(meta.id.expect("session_meta.id"));
        }
        for event in run_events {
            let payload = &event["payload"];
            let session = text(payload, "session_id");
            assert!(text(payload, "transcript_path").ends_with(&format!("-{session}.jsonl")));
            assert!(sessions.iter().any(|id| id == session), "{session}");
            let turn = payload["turn_id"].as_str();
            match text(event, "event") {
                // A Stop names the turn whose end the rollout records.
                "Stop" => {
                    let turn = turn.expect("Stop turn_id");
                    assert!(turns("task_complete").contains(&turn), "{turn}");
                    stops.push(turn);
                }
                // A UserPromptSubmit names a started turn; its start record was written first.
                "UserPromptSubmit" => {
                    let mut started = of("task_started").into_iter();
                    let started = started
                        .find(|record| record["payload"]["turn_id"].as_str() == turn)
                        .expect("the submitted turn's start record");
                    assert!(at(&started["timestamp"]) < at(&event["received_at"]));
                }
                other => assert_eq!((other, turn), ("SessionStart", None)),
            }
        }
        // No hook fires at launch, and the rollout file is born with the first prompt.
        assert_eq!(run["hooks_fired_before_first_prompt"], 0);
        for stat in run["rollout_stats"].as_array().expect("stats") {
            assert!(at(&stat["file_birth"]) > at(&run["launched_at"]));
            assert_eq!(stat["records_without_top_level_timestamp"], 0);
        }
        // Every started turn has an end that names it.
        let ends = [turns("task_complete"), turns("turn_aborted")].concat();
        assert!(turns("task_started").iter().all(|turn| ends.contains(turn)));
        // An interrupted turn fires no Stop.
        assert!(
            turns("turn_aborted")
                .iter()
                .all(|turn| !stops.contains(turn))
        );
    }
    assert_eq!(stops.len(), 2, "captured Stop hooks");
    // The turn the model failed ends with its own record and no Stop.
    let failed = events(&fixture, "tui_bypass_model_error");
    assert!(failed.iter().all(|event| event["event"] != "Stop"));

    // /clear fires no hook; the next prompt opens a new session and its SessionStart says so.
    let cleared = events(&fixture, "tui_bypass_startup_clear_abort");
    let starts = cleared
        .iter()
        .filter(|event| event["event"] == "SessionStart");
    let sources: Vec<_> = starts
        .map(|event| {
            (
                text(&event["payload"], "source"),
                text(&event["payload"], "session_id"),
            )
        })
        .collect();
    assert_eq!(sources.len(), 2);
    assert_eq!((sources[0].0, sources[1].0), ("startup", "clear"));
    assert_ne!(sources[0].1, sources[1].1);
}
