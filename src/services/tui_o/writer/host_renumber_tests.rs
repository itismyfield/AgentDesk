//! First adoption through the real host after a reboot renumbered a logged transcript's dev.

use super::*;
use crate::services::tui_o::shadow::capture::renumber;

const REBOOT: u64 = 1 << 40;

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
