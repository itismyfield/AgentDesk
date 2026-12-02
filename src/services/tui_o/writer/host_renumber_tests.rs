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
async fn a_renumbered_source_legacy_stays_behind_is_given_up_only_after_the_stall() {
    let (harness, path) = fresh(startup);
    let logged = source_id_for("s1", &path).unwrap();
    let debt = closed_turn("m0", "undelivered");
    append(&path, &debt);
    let _reboot = renumber::shift(&path, REBOOT);
    harness.gate.acquired();
    let _selected = test_override::force_candidates(&[(CHANNEL, ClaudeTui)]);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    let legacy = Cursor {
        path: path.clone(),
        cursor: debt.len() as u64,
        frontier: 0,
    };
    *io.legacy.lock().unwrap() = Some(Arc::new(legacy));
    let tasks = start_host(&harness, &io, &ready);
    polls(3).await;
    assert_eq!(adoption(CHANNEL), Adoption::Deferred);
    let minutes = |n: u64| std::time::Duration::from_secs(n * 60);
    tokio::time::sleep(minutes(39)).await;
    assert_eq!(adoption(CHANNEL), Adoption::Deferred);
    // A renumbered file that stays still keeps the stall clock running to its end.
    tokio::time::sleep(minutes(3)).await;
    assert_eq!(adoption(CHANNEL), Adoption::Committed);
    let init = harness.store.read_init(CHANNEL).unwrap().unwrap();
    assert_eq!(init.sources[0].source_id, logged);
    assert_eq!(io.alarms.halted(), []);
    abort(tasks);
}
