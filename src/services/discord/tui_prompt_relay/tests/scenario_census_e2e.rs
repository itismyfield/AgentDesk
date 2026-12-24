//! Census and production replay over `tests/e2e/tui_relay/scenarios`.
//!
//! Each scenario file is the only source of truth for its own class and for
//! why an excluded one is excluded; nothing here carries a per-scenario list.
//! The pinned census is the independent half of the comparison, so adding,
//! deleting or reclassifying a file fails here instead of quietly moving the
//! executed count.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc;

use serde_yaml::Value;

use crate::services::agent_protocol::StreamMessage;
use crate::services::session_backend::{StreamLineState, process_claude_transcript_line};

const SCENARIO_SUBDIR: &str = "tests/e2e/tui_relay/scenarios";
const RUNNABLE_CLASS: &str = "fixture";

// Pinned on purpose. Derive these from the scan instead and the census becomes
// an identity that stays green when a scenario file is deleted or added.
const CENSUS_FIXTURE: usize = 1;
const CENSUS_LIVE: usize = 30;
const CENSUS_UNSUPPORTED: usize = 3;
const CENSUS_TOTAL: usize = CENSUS_FIXTURE + CENSUS_LIVE + CENSUS_UNSUPPORTED;

struct Scenario {
    id: String,
    file: String,
    coverage_class: String,
    agent_mode: String,
    skip_reason: Option<String>,
    steps: Vec<Value>,
    assertions: Vec<Value>,
}

fn scenario_dir() -> PathBuf {
    PathBuf::from(crate::runtime_layout::REPO_ROOT).join(SCENARIO_SUBDIR)
}

fn text_of(node: &Value, key: &str) -> Option<String> {
    node.get(key)
        .and_then(Value::as_str)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn seq_of(node: &Value, key: &str) -> Vec<Value> {
    node.get(key)
        .and_then(Value::as_sequence)
        .cloned()
        .unwrap_or_default()
}

fn load_scenarios() -> Vec<Scenario> {
    let dir = scenario_dir();
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
        .map(|entry| entry.expect("scenario directory entry").path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "yaml")
        })
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|path| {
            let file = path
                .file_name()
                .expect("scenario file name")
                .to_string_lossy()
                .into_owned();
            let raw = std::fs::read_to_string(path)
                .unwrap_or_else(|error| panic!("read {file}: {error}"));
            let doc: Value =
                serde_yaml::from_str(&raw).unwrap_or_else(|error| panic!("parse {file}: {error}"));
            Scenario {
                id: text_of(&doc, "id").unwrap_or_else(|| panic!("{file} must declare id")),
                coverage_class: text_of(&doc, "coverage_class")
                    .unwrap_or_else(|| panic!("{file} must declare coverage_class")),
                agent_mode: text_of(&doc, "agent_mode")
                    .unwrap_or_else(|| panic!("{file} must declare agent_mode")),
                skip_reason: text_of(&doc, "skip_reason"),
                steps: seq_of(&doc, "steps"),
                assertions: seq_of(&doc, "assertions"),
                file,
            }
        })
        .collect()
}

fn is_runnable(scenario: &Scenario) -> bool {
    scenario.coverage_class == RUNNABLE_CLASS
}

/// The reason an excluded scenario is excluded, read back out of its own file.
fn exclusion_reason(scenario: &Scenario) -> String {
    match scenario.coverage_class.as_str() {
        "live" => format!(
            "live: agent_mode={} needs a live provider session",
            scenario.agent_mode
        ),
        "unsupported-known-gap" => {
            let declared = scenario.skip_reason.as_deref().unwrap_or_else(|| {
                panic!(
                    "{} declares coverage_class=unsupported-known-gap and must carry skip_reason",
                    scenario.file
                )
            });
            let head = declared.split_whitespace().take(9).collect::<Vec<_>>();
            format!("unsupported-known-gap: {}...", head.join(" "))
        }
        other => panic!(
            "{} declares unknown coverage_class={other:?}",
            scenario.file
        ),
    }
}

fn class_tally(scenarios: &[Scenario]) -> BTreeMap<String, usize> {
    let mut tally = BTreeMap::new();
    for scenario in scenarios {
        *tally.entry(scenario.coverage_class.clone()).or_insert(0) += 1;
    }
    tally
}

fn to_json(frame: &Value) -> serde_json::Value {
    serde_json::to_value(frame).expect("scenario frame is JSON representable")
}

fn push_text(out: &mut String, message: &StreamMessage) {
    match message {
        StreamMessage::Text { content } => out.push_str(content),
        StreamMessage::Done { result, .. } => out.push_str(result),
        StreamMessage::TaskNotification { summary, .. } => out.push_str(summary),
        _ => return,
    }
    out.push('\n');
}

fn replay_claude(frames: &[Value]) -> String {
    let (sender, receiver) = mpsc::channel();
    let mut state = StreamLineState::new();
    for frame in frames {
        let line = to_json(frame).to_string();
        assert!(
            process_claude_transcript_line(&line, &sender, &mut state),
            "production Claude parser closed the channel on {line}"
        );
    }
    drop(sender);
    let mut out = String::new();
    for message in receiver.try_iter() {
        push_text(&mut out, &message);
    }
    if let Some(result) = state.final_result.as_ref() {
        out.push_str(result);
        out.push('\n');
    }
    out
}

fn production_replay(scenario: &Scenario) -> String {
    let mut produced = String::new();
    let mut replays = 0usize;
    for step in &scenario.steps {
        let Some(spec) = step.get("replay_fixture") else {
            continue;
        };
        let provider = text_of(spec, "provider")
            .unwrap_or_else(|| panic!("{} replay_fixture must declare provider", scenario.file));
        let frames = seq_of(spec, "frames");
        assert!(
            !frames.is_empty(),
            "{} replay_fixture must declare frames",
            scenario.file
        );
        assert_eq!(
            provider, "claude",
            "{} replay_fixture provider",
            scenario.file
        );
        produced.push_str(&replay_claude(&frames));
        replays += 1;
    }
    assert!(
        replays > 0,
        "{} is classed {RUNNABLE_CLASS} but declares no replay_fixture step",
        scenario.file
    );
    produced
}

fn declared_markers(scenario: &Scenario) -> Vec<String> {
    scenario
        .assertions
        .iter()
        .filter_map(|spec| text_of(spec, "text_present"))
        .collect()
}

#[test]
fn scenario_census_matches_the_pinned_class_distribution() {
    let scenarios = load_scenarios();
    let tally = class_tally(&scenarios);
    let expected = BTreeMap::from([
        (RUNNABLE_CLASS.to_string(), CENSUS_FIXTURE),
        ("live".to_string(), CENSUS_LIVE),
        ("unsupported-known-gap".to_string(), CENSUS_UNSUPPORTED),
    ]);
    assert_eq!(
        tally,
        expected,
        "scenario class distribution drifted; {} files under {}",
        scenarios.len(),
        SCENARIO_SUBDIR
    );
    assert_eq!(
        scenarios.len(),
        CENSUS_TOTAL,
        "scenario file count drifted from the pinned census"
    );
}

#[test]
fn every_excluded_scenario_names_its_reason_in_its_own_file() {
    let scenarios = load_scenarios();
    let mut by_reason: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for scenario in scenarios.iter().filter(|scenario| !is_runnable(scenario)) {
        by_reason
            .entry(exclusion_reason(scenario))
            .or_default()
            .push(scenario.id.clone());
    }
    let excluded: usize = by_reason.values().map(Vec::len).sum();
    println!("excluded {excluded} of {CENSUS_TOTAL} scenarios:");
    for (reason, ids) in &by_reason {
        println!("  {:>2} x {reason} [{}]", ids.len(), ids.join(", "));
    }
    assert_eq!(
        excluded,
        CENSUS_TOTAL - CENSUS_FIXTURE,
        "excluded count drifted from the pinned census"
    );
}

#[test]
fn runnable_scenarios_replay_their_declared_markers_through_production_parsers() {
    let scenarios = load_scenarios();
    let runnable: Vec<&Scenario> = scenarios.iter().filter(|s| is_runnable(s)).collect();
    assert_eq!(
        runnable.len(),
        CENSUS_FIXTURE,
        "runnable scenario count drifted from the pinned census"
    );
    for scenario in &runnable {
        let produced = production_replay(scenario);
        let markers = declared_markers(scenario);
        assert!(
            !markers.is_empty(),
            "{} declares no text_present assertion to judge its replay by",
            scenario.file
        );
        for marker in &markers {
            assert!(
                produced.contains(marker.as_str()),
                "{} replayed through the production parser without {marker:?}; produced={produced:?}",
                scenario.file
            );
        }
        println!(
            "ran {} ({}) markers={}",
            scenario.id,
            scenario.file,
            markers.len()
        );
    }
}

#[test]
fn e25_task_complete_body_and_streamed_text_relay_exactly_once() {
    let scenario: Value = serde_yaml::from_str(include_str!(
        "../../../../../tests/e2e/tui_relay/scenarios/retired/E-25-codex-modern-schema-fixture.yaml"
    ))
    .unwrap();
    let mut frames = seq_of(&scenario, "steps")
        .iter()
        .filter_map(|step| step.get("replay_fixture"))
        .find(|spec| text_of(spec, "provider").as_deref() == Some("codex"))
        .map(|spec| {
            seq_of(spec, "frames")
                .iter()
                .map(to_json)
                .collect::<Vec<_>>()
        })
        .expect("E-25 must declare Codex replay frames");
    let streamed = frames
        .iter()
        .find_map(|frame| {
            frame
                .pointer("/payload/content/0/text")
                .and_then(|v| v.as_str())
        })
        .expect("E-25 must stream a response item")
        .to_owned();
    let terminal = frames
        .iter()
        .position(|frame| {
            frame.pointer("/payload/type").and_then(|v| v.as_str()) == Some("task_complete")
        })
        .expect("E-25 must complete its turn");
    let fallback = frames[terminal]["payload"]["last_agent_message"]
        .as_str()
        .expect("E-25 must include a task_complete body")
        .to_owned();

    let replay = |frames: &[serde_json::Value]| {
        let file = tempfile::NamedTempFile::new().unwrap();
        let jsonl = frames
            .iter()
            .map(|frame| format!("{frame}\n"))
            .collect::<String>();
        std::fs::write(file.path(), jsonl).unwrap();
        let (tx, rx) = mpsc::channel();
        crate::services::codex_tui::rollout_tail::replay_rollout_file(file.path(), 0, &tx).unwrap();
        let finals = rx
            .try_iter()
            .filter_map(|message| match message {
                StreamMessage::Done { result, .. } => Some(result),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(finals.len(), 1);
        finals.into_iter().next().unwrap()
    };

    assert!(!fallback.is_empty());
    let relayed = replay(&frames);
    assert_eq!(relayed, format!("{streamed}\n\n{fallback}"));
    for body in [format!("{fallback}{streamed}"), streamed.clone()] {
        frames[terminal]["payload"]["last_agent_message"] = serde_json::Value::String(body.clone());
        assert_eq!(replay(&frames), body);
    }
}
