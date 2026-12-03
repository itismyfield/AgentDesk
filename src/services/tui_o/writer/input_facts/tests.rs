use std::collections::BTreeSet;
use std::io::Write;
use std::sync::Mutex;

use serde_json::{Value, json};

use super::reactions::{InputReaction, ReactionPort, reconcile};
use super::*;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::shadow::capture::file_identity;

fn binding(path: &std::path::Path, provider: ShadowProvider, channel_id: u64) -> SourceBinding {
    let (dev, ino) = file_identity(&std::fs::metadata(path).unwrap());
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

fn codex_parent(
    root: &std::path::Path,
    name: &str,
    channel: u64,
    records: &[Value],
) -> SourceBinding {
    let path = root.join(name);
    let meta = json!({"type":"session_meta","payload":{"id":"parent","cwd":root}});
    std::fs::write(&path, format!("{meta}\n")).unwrap();
    append(&path, records);
    binding(&path, ShadowProvider::Codex, channel)
}

// A closer of a turn opened without a native id ends the turn without proving it completed.
#[test]
fn anonymous_turn_close_preserves_idle_and_ordered_close() {
    let root = tempfile::tempdir().unwrap();
    let claude = root.path().join("claude.jsonl");
    std::fs::write(&claude, "").unwrap();
    let anonymous = json!({"type":"user","message":{"content":"anonymous"}});
    append(&claude, &[idle(), anonymous, idle()]);
    let unnamed = |kind: &str| json!({"type":"event_msg", "payload":{"type":kind}});
    let codex = codex_parent(
        root.path(),
        "codex.jsonl",
        34,
        &[unnamed("task_started"), unnamed("task_complete")],
    );
    for binding in [binding(&claude, ShadowProvider::Claude, 33), codex] {
        let mut facts = InputFacts::open(binding).unwrap();
        assert_eq!(facts.poll(u64::MAX).unwrap().state, TurnState::Idle);
        assert_eq!(shapes(&facts).last().unwrap(), "closed - aborted=false");
    }
}
