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
async fn a_writer_restarted_after_the_volume_renumbered_continues_from_its_cursor() {
    let (harness, a_path, a, bindings) = started(&row("m0", "before the switch"));
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    append(&a_path, &row("m1", "first"));
    polls(3).await;
    halt(stop, task).await;

    let reboot = renumber::shift(&a_path, REBOOT);
    let a1 = live(&a_path, &a);
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    append(&a_path, &row("m2", "second"));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["first", "second"]);
    assert_eq!(harness.alarms.taken(), []);
    // The resume logged after the reboot names the same file with its new dev.
    bindings.commit(rotate(2, &a, &a1, BindingCause::Resume));
    append(&a_path, &row("m3", "third"));
    polls(12).await;
    assert_eq!(harness.port.posts(), ["first", "second", "third"]);
    assert_eq!(copies(&harness, &a), 1);
    assert!(harness.channel().rotation().unwrap().successors.is_empty());
    assert_eq!(harness.channel().binding_checkpoint().unwrap(), Some(2));
    assert_eq!(harness.alarms.taken(), []);
    halt(stop, task).await;

    drop(reboot);
    let _again = renumber::shift(&a_path, SECOND_REBOOT);
    let a2 = live(&a_path, &a);
    bindings.commit(rotate(3, &a1, &a2, BindingCause::Resume));
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
    append(&a_path, &row("m4", "fourth"));
    polls(12).await;
    assert_eq!(harness.port.posts(), ["first", "second", "third", "fourth"]);
    assert_eq!(copies(&harness, &a), 1);
    assert!(harness.channel().rotation().unwrap().successors.is_empty());
    assert_eq!(harness.channel().binding_checkpoint().unwrap(), Some(3));
    assert_eq!(harness.alarms.taken(), []);
    halt(stop, task).await;
}
