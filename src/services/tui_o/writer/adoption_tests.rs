#![cfg(unix)]

use super::{LegacyCursor, LegacyView, WriterAlarm, pin};
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::writer::binding::{BindingCause, BindingTarget};
use crate::services::tui_o::writer::test_support::{CHANNEL, append, bound, row};
use std::path::PathBuf;

struct Legacy {
    path: PathBuf,
    cursor: u64,
    frontier: u64,
}

impl LegacyView for Legacy {
    fn started(&self) -> bool {
        true
    }

    fn cursor(&self, tmux: &str) -> LegacyCursor {
        assert_eq!(tmux, "tmux");
        LegacyCursor::Bound {
            path: self.path.clone(),
            offset: self.cursor,
        }
    }

    fn frontier(&self, _: u64, _: &str, _: u64) -> Option<u64> {
        Some(self.frontier)
    }

    fn tail_running(&self, _: &str) -> bool {
        false
    }
}

#[test]
fn recap_is_undelivered_output_without_reopening_adoption_turn() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("current.jsonl");
    let closed_turn = [
        br#"{"type":"user","uuid":"question","message":{"content":"question"}}"#.as_slice(),
        b"\n",
        &row("first", "answer"),
        br#"{"type":"system","subtype":"turn_duration","durationMs":5}"#,
        b"\n",
    ]
    .concat();
    std::fs::write(&path, &closed_turn).unwrap();
    let source = source_id_for("unit", &path).unwrap();
    let before = closed_turn.len() as u64;
    let recap = include_bytes!("../../../../tests/fixtures/claude_away_summary.jsonl");
    append(&path, recap);
    let end = std::fs::metadata(&path).unwrap().len();
    let events = [bound(
        1,
        None,
        BindingTarget::Source(source),
        BindingCause::Startup,
        None,
    )];
    let mut legacy = Legacy {
        path,
        cursor: end,
        frontier: before,
    };
    let snapshot = pin(&legacy, &events, CHANNEL).expect("recap cannot reopen the completed turn");
    assert!(snapshot.owed().is_some(), "recap is still owed");
    assert!(
        matches!(snapshot.abandoned(), Some(WriterAlarm::Abandoned { from, to, .. })
            if from == before && to == end)
    );

    legacy.frontier = end;
    let settled = pin(&legacy, &events, CHANNEL).unwrap();
    assert!(settled.owed().is_none());
    assert!(settled.abandoned().is_none());
}
