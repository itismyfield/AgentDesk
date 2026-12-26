//! First adoption through the real host after a reboot renumbered a logged transcript's dev.

use super::*;
use crate::services::tui_o::shadow::capture::renumber;

const REBOOT: u64 = 1 << 40;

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
    let _selected = test_override::reserve_channels(&[(CHANNEL, ClaudeTui)]);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    let tasks = start_host(&harness, &io, &ready);
    polls(3).await;
    assert_eq!(adoption(CHANNEL), Adoption::Committed);
    let init = harness.store.read_init(CHANNEL).unwrap().unwrap();
    assert_eq!(init.sources[0].source_id, logged);
    assert_eq!(
        init.sources[0].delivery_start,
        std::fs::metadata(path).unwrap().len()
    );
    assert!(harness.port.posts().is_empty());
    assert_eq!(io.alarms.halted(), []);
    abort(tasks);
}
