use chrono::{DateTime, TimeDelta, Utc};

use super::*;
use crate::services::tui_o::writer::test_support::transition::{started, transcript};

#[path = "archived_source_tests.rs"]
mod archived_source;

#[path = "archive_boot_tests.rs"]
mod archive_boot;

fn row_at(id: &str, text: &str, at: DateTime<Utc>) -> Vec<u8> {
    let mut value: serde_json::Value = serde_json::from_slice(&row(id, text)).unwrap();
    value["timestamp"] = at.to_rfc3339().into();
    let mut line = serde_json::to_vec(&value).unwrap();
    line.push(b'\n');
    line
}

fn rotate(seq: u64, old: &SourceId, new: &SourceId, cause: BindingCause) -> BindingEvent {
    let target = BindingTarget::Source(new.clone());
    bound(seq, Some(old), target, cause, Some(old))
}

fn retired(harness: &Harness, source: &SourceId) -> bool {
    harness.channel().cursor(source).unwrap().retired
}

#[tokio::test(start_paused = true)]
async fn a_bind_waiting_for_its_file_alarms_once_late_and_its_resolution_attaches_it() {
    let (harness, a_path, a, bindings) = started(&row("m0", "before the switch"));
    let pending = BindingTarget::Pending {
        payload_session_id: "s2".into(),
        payload_transcript_path: a_path.with_file_name("b.jsonl"),
    };
    let mut late = bound(2, Some(&a), pending, BindingCause::Clear, None);
    late.committed_at = Utc::now() - TimeDelta::minutes(2);
    bindings.commit(late);
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    polls(3).await;
    assert_eq!(
        harness.alarms.taken(),
        [WriterAlarm::BindingPending { seq: 2 }]
    );
    assert_eq!(harness.channel().binding_checkpoint().unwrap(), Some(1));
    let (_, b) = transcript(&a_path, "b.jsonl", "s2", &row("n1", "resolved"));
    let resolved = BindingRecord::Resolved {
        resolves_seq: 2,
        source: b.clone(),
    };
    bindings.commit(event(3, resolved, Utc::now()));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["resolved"]);
    assert_eq!(harness.channel().binding_checkpoint().unwrap(), Some(3));
    assert_eq!(harness.alarms.taken(), []);
    halt(stop, task).await;
}

fn codex_line(value: serde_json::Value) -> Vec<u8> {
    let mut line = serde_json::to_vec(&value).unwrap();
    line.push(b'\n');
    line
}

#[path = "fork_mask_tests.rs"]
mod fork_mask_tests;
#[path = "fork_tests.rs"]
mod fork_tests;
#[path = "recovery_tests.rs"]
mod recovery_tests;

#[cfg(unix)]
#[path = "renumber_tests.rs"]
mod renumber_tests;
#[path = "retire_tests.rs"]
pub(crate) mod retire_tests;
#[cfg(unix)]
#[path = "source_identity_tests.rs"]
mod source_identity_tests;
#[path = "switch_tests.rs"]
mod switch_tests;
