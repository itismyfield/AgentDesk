use std::collections::BTreeSet;
use std::io::Write;
use std::sync::Mutex;

use serde_json::{Value, json};

use super::reactions::ReactionPort;
use super::*;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::shadow::capture::{stat, file_identity};

fn binding(path: &std::path::Path, provider: ShadowProvider, channel_id: u64) -> SourceBinding {
    let (dev, ino) = file_identity(&stat::path(path).unwrap());
    SourceBinding {
        channel_id,
        provider,
        source: SourceId {
            session_id: "parent".into(),
            path: path.into(),
            dev,
            ino,
        },
    }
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

fn codex(kind: &str, id: &str) -> Value {
    json!({"type":"event_msg", "payload":{"type":kind, "turn_id":id}})
}

#[derive(Default)]
struct Reactions {
    visible: Mutex<BTreeSet<(u64, u64, char)>>,
    calls: Mutex<Vec<(char, bool)>>,
    fail: Mutex<Option<(char, bool)>>,
}

impl ReactionPort for Reactions {
    async fn set(
        &self,
        channel: u64,
        message: u64,
        emoji: char,
        present: bool,
    ) -> Result<(), String> {
        self.calls.lock().unwrap().push((emoji, present));
        if *self.fail.lock().unwrap() == Some((emoji, present)) {
            return Err("reaction unavailable".into());
        }
        let mut visible = self.visible.lock().unwrap();
        if present {
            visible.insert((channel, message, emoji));
        } else {
            visible.remove(&(channel, message, emoji));
        }
        Ok(())
    }
}

#[test]
fn strict_codex_parent_header_rejects_absence_mismatch_child_and_poll_changes() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("parent.jsonl");
    let parent = json!({"type":"session_meta","payload":{"id":"parent","cwd":root.path(),"source":"cli","originator":"codex-tui"}});
    for contents in [
        "".to_string(),
        "not json\n".into(),
        format!(
            "{}\n",
            json!({"type":"session_meta","payload":{"id":"other","source":"cli"}})
        ),
        format!("{}", parent),
        format!("{}\n", "x".repeat(65537)),
    ] {
        std::fs::write(&path, contents).unwrap();
        assert!(InputFacts::open(binding(&path, ShadowProvider::Codex, 29)).is_err());
    }
    std::fs::write(&path, format!("{parent}\n")).unwrap();
    let mut facts = InputFacts::open(binding(&path, ShadowProvider::Codex, 29)).unwrap();
    append(
        &path,
        &[
            codex("task_started", "parent"),
            codex("task_complete", "parent"),
            codex("task_started", "next"),
        ],
    );
    assert_eq!(
        facts.poll(u64::MAX).unwrap().state,
        TurnState::Open {
            native_turn_id: Some("next".into())
        },
        "intermediate idle cannot escape ordered batch"
    );
    std::fs::write(
        &path,
        format!(
            "{}\n",
            json!({"type":"session_meta","payload":{"id":"other","source":"cli"}})
        ),
    )
    .unwrap();
    assert!(facts.poll(u64::MAX).is_err());
    std::fs::write(&path, format!("{parent}\n")).unwrap();
    assert!(
        facts.poll(u64::MAX).is_err(),
        "halted source cannot silently recover"
    );
    assert!(
        crate::services::codex_tui::rollout_index::strict_parent_session(
            &root.path().join("missing"),
            "parent"
        )
        .is_err()
    );
}

fn shape(event: &Ordered) -> String {
    let id = |id: &Option<String>| id.clone().unwrap_or_else(|| "-".into());
    match event {
        Ordered::Opened { native_turn_id, .. } => format!("opened {}", id(native_turn_id)),
        Ordered::Closed {
            native_turn_id,
            aborted,
            ..
        } => format!("closed {} aborted={aborted}", id(native_turn_id)),
        Ordered::Input { record_key, .. } => format!("input {}", id(record_key)),
    }
}

fn shapes(facts: &InputFacts) -> Vec<String> {
    facts.events().iter().map(shape).collect()
}

// Input injected while a turn runs joins that turn; only its closer ends it.
#[test]
fn a_prompt_inside_an_open_turn_keeps_that_turn() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("parent.jsonl");
    std::fs::write(&path, "").unwrap();
    let mut facts = InputFacts::open(binding(&path, ShadowProvider::Claude, 23)).unwrap();
    append(&path, &[user("a", "first"), user("b", "while busy")]);
    let open_a = TurnState::Open {
        native_turn_id: Some("a".into()),
    };
    assert_eq!(facts.poll(u64::MAX).unwrap().state, open_a);
    assert_eq!(shapes(&facts), ["opened a"]);
    append(&path, &[idle()]);
    assert_eq!(facts.poll(u64::MAX).unwrap().state, TurnState::Idle);
    assert_eq!(shapes(&facts), ["closed a aborted=false"]);
}
