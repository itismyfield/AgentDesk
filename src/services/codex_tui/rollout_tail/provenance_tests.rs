use super::*;
use crate::services::tui_o::shadow::capture::{file_identity, stat};
use std::io::Write;

struct Fixture {
    _dir: tempfile::TempDir,
    source: SourceId,
    header_end: u64,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        let header = serde_json::json!({"type":"session_meta", "payload":{
            "id":"parent", "cwd":dir.path(), "source":"cli", "originator":"codex-tui"
        }})
        .to_string()
            + "\n";
        std::fs::write(&path, &header).unwrap();
        let (dev, ino) = file_identity(&stat::path(&path).unwrap());
        Self {
            _dir: dir,
            source: SourceId {
                session_id: "parent".into(),
                path,
                dev,
                ino,
            },
            header_end: header.len() as u64,
        }
    }

    fn append(&self, value: Value) -> (u64, u64) {
        let start = self.len();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.source.path)
            .unwrap();
        writeln!(file, "{value}").unwrap();
        (start, self.len())
    }

    fn event(&self, kind: &str, id: Option<&str>) -> (u64, u64) {
        self.append(serde_json::json!({"type":"event_msg", "payload":{"type":kind,"turn_id":id}}))
    }

    fn len(&self) -> u64 {
        std::fs::metadata(&self.source.path).unwrap().len()
    }

    fn anchor(&self) -> NativeTurnAnchor {
        records(&self.source, self.header_end, self.len())
            .unwrap()
            .iter()
            .find_map(|record| match fact(record, &self.source).unwrap() {
                Fact::Opened(Some(native_turn_id)) => Some(NativeTurnAnchor {
                    native_turn_id,
                    start: record.start,
                }),
                _ => None,
            })
            .unwrap()
    }
}

#[test]
fn strict_terminal_rejects_anonymous_foreign_and_synthetic_closers() {
    for kind in ["task_complete", "turn_aborted"] {
        for id in [None, Some(""), Some(" \t "), Some("foreign")] {
            let fixture = Fixture::new();
            fixture.event("task_started", Some("old"));
            let anchor = fixture.anchor();
            fixture.event(kind, id);
            assert_eq!(
                terminal_end(&fixture.source, &anchor, fixture.len()),
                Err("unnamed_or_foreign_terminal")
            );
        }
        let fixture = Fixture::new();
        fixture.event("task_started", Some("old"));
        let anchor = fixture.anchor();
        fixture.append(serde_json::json!({"type":"event_msg", "payload":{"type":kind,"turn_id":"old","synthetic":true}}));
        assert_eq!(
            terminal_end(&fixture.source, &anchor, fixture.len()),
            Err("unknown_native_schema")
        );
    }
}

#[test]
fn replay_rejects_successor_duplicate_unknown_schema_and_torn_record() {
    for id in [None, Some("old"), Some("successor")] {
        let fixture = Fixture::new();
        fixture.event("task_started", Some("old"));
        let anchor = fixture.anchor();
        fixture.event("task_started", id);
        fixture.event("task_complete", Some("old"));
        assert_eq!(
            terminal_end(&fixture.source, &anchor, fixture.len()),
            Err("successor_or_duplicate_opener")
        );
    }
    let fixture = Fixture::new();
    fixture.event("task_started", Some("old"));
    let anchor = fixture.anchor();
    fixture.event("future_boundary", Some("old"));
    assert_eq!(
        terminal_end(&fixture.source, &anchor, fixture.len()),
        Err("unknown_native_schema")
    );
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&fixture.source.path)
        .unwrap();
    write!(file, "{{\"type\":\"event_msg\"").unwrap();
    assert_eq!(
        terminal_end(&fixture.source, &anchor, fixture.len()),
        Err("incomplete_native_record")
    );
}
