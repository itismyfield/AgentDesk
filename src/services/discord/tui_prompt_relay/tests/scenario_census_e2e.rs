use std::sync::mpsc;

use serde_yaml::Value;

use crate::services::agent_protocol::StreamMessage;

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

fn to_json(frame: &Value) -> serde_json::Value {
    serde_json::to_value(frame).expect("scenario frame is JSON representable")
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
