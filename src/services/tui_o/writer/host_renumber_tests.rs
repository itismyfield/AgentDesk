//! First adoption through the real host after a reboot renumbered a logged transcript's dev.

use super::*;
use crate::services::tui_o::shadow::capture::{renumber, same_file};

const REBOOT: u64 = 1 << 40;

fn line(seq: u64, old: Option<&SourceId>, new: &SourceId, cause: p5::BindingCause) -> Vec<u8> {
    let event = p5::BindingEvent {
        seq,
        channel_id: CHANNEL,
        provider: "claude".into(),
        tmux_session: "tmux".into(),
        execution_nonce: None,
        old: old.cloned(),
        new: p5::BindingTarget::Source(new.clone()),
        cause,
        parent_hint: None,
        evidence: p5::BindingEvidence {
            hook_event: None,
            received_at: Utc::now(),
        },
        committed_at: Utc::now(),
    };
    let mut line = serde_json::to_vec(&event).unwrap();
    line.push(b'\n');
    line
}

fn closed_turn(id: &str, text: &str) -> Vec<u8> {
    let closed = serde_json::json!({"type":"system", "subtype":"turn_duration", "durationMs":5});
    [row(id, text), format!("{closed}\n").into_bytes()].concat()
}

#[tokio::test(start_paused = true)]
async fn a_new_empty_channel_whose_transcript_was_renumbered_is_activated() {
    let (harness, path) = fresh(startup);
    let logged = source_id_for("s1", &path).unwrap();
    let _reboot = renumber::shift(&path, REBOOT);
    harness.gate.acquired();
    let _selected = test_override::force_candidates(&[(CHANNEL, ClaudeTui)]);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    let tasks = start_host(&harness, &io, &ready);
    polls(3).await;
    assert!(ready.accepts(CHANNEL));
    assert_eq!(io.alarms.halted(), []);
    let init = harness.store.read_init(CHANNEL).unwrap().unwrap();
    assert_eq!(init.sources[0].source_id, logged);
    append(&path, &row("m1", "first"));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["first"]);
    abort(tasks);
}
