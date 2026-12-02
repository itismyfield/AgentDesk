//! A reboot renumbers a transcript's dev while its inode stays: a restarted writer reads it as the
//! source it stored, and a replaced or rewritten file still halts.

use std::io::{Seek, SeekFrom};

use super::*;
use crate::services::tui_o::shadow::capture::{renumber, same_file};
use crate::services::tui_o::store::spool::source_key;

const REBOOT: u64 = 1 << 40;
const SECOND_REBOOT: u64 = 1 << 41;

/// `stored`'s file as a stat names it now, after a renumber.
fn live(path: &Path, stored: &SourceId) -> SourceId {
    let now = source_id_for(&stored.session_id, path).unwrap();
    assert!(
        now.dev != stored.dev && same_file(&now, stored),
        "{now:?} vs {stored:?}"
    );
    now
}

fn copies(harness: &Harness, source: &SourceId) -> usize {
    let cursors = harness.channel().cursors().cloned().collect::<Vec<_>>();
    cursors
        .iter()
        .filter(|c| same_file(&c.source, source))
        .count()
}

fn halted_with(harness: &Harness, wanted: &str) -> bool {
    let alarms = harness.alarms.taken();
    matches!(alarms.as_slice(), [WriterAlarm::Halted { detail }] if detail.contains(wanted))
}

#[tokio::test(start_paused = true)]
async fn a_renumbered_source_replaced_shrunk_or_rewritten_still_halts_the_restart() {
    let wanted = [
        ("replaced", "source reopen: source replaced"),
        ("same bytes, new inode", "source reopen: source replaced"),
        ("shrunk", "source reopen: source holds"),
        ("rewritten", "source bytes before the cursor changed"),
    ];
    for (case, wanted) in wanted {
        let (harness, a_path, _, bindings) = started(&row("m0", "before the switch"));
        let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
        append(&a_path, &row("m1", "first"));
        polls(3).await;
        halt(stop, task).await;
        let bytes = std::fs::read(&a_path).unwrap();
        // The renumbered inode stays linked, so no other test's file takes its number.
        std::fs::hard_link(&a_path, a_path.with_file_name("kept.jsonl")).unwrap();
        let _reboot = renumber::shift(&a_path, REBOOT);
        let next = a_path.with_file_name("next.jsonl");
        match case {
            "replaced" => {
                std::fs::write(&next, &row("x0", "another session")).unwrap();
                std::fs::rename(&next, &a_path).unwrap();
            }
            "same bytes, new inode" => {
                std::fs::write(&next, &bytes).unwrap();
                std::fs::rename(&next, &a_path).unwrap();
            }
            "shrunk" => {
                let file = std::fs::OpenOptions::new()
                    .write(true)
                    .open(&a_path)
                    .unwrap();
                file.set_len(bytes.len() as u64 - 5).unwrap();
            }
            _ => {
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .open(&a_path)
                    .unwrap();
                file.seek(SeekFrom::Start(10)).unwrap();
                file.write_all(&[bytes[10] ^ 1]).unwrap();
            }
        }
        let (_stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
        polls(3).await;
        assert!(task.is_finished(), "{case}");
        assert!(halted_with(&harness, wanted), "{case}");
        assert_eq!(harness.port.posts(), ["first"], "{case}");
    }
}
