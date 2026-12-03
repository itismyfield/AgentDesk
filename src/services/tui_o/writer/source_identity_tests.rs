//! A Claude hook may fill the empty session of a stored source on a renumbered dev: O reads it as
//! that source, keeps sources already stored apart, and halts on changed earlier bytes.

use std::io::{Seek, SeekFrom};

use super::*;
use crate::services::tui_o::shadow::capture::renumber;
use crate::services::tui_o::store::rotation::{Boundary, SourceLink};
use crate::services::tui_o::store::spool::source_key;
use crate::services::tui_o::writer::rotation::{Sources, probe};

const REBOOT: u64 = 1 << 40;
const SECOND_REBOOT: u64 = 1 << 41;

#[path = "park_alias_tests.rs"]
mod park_alias;

/// A switched-over channel whose startup bound `t.jsonl` with an empty session.
fn started_empty(body: &[u8]) -> (Harness, PathBuf, SourceId, Arc<FakeBindings>) {
    let mut stored = None;
    let harness = Harness::build(|runtime| {
        let path = runtime.join("t.jsonl");
        std::fs::write(&path, body).unwrap();
        let source_id = source_id_for("", &path).unwrap();
        stored = Some((path, source_id.clone()));
        let (delivery_start, prefix_hash) = (body.len() as u64, hex::encode(Sha256::digest(body)));
        vec![InitSource {
            source_id,
            delivery_start,
            prefix_hash,
        }]
    });
    let (path, source) = stored.unwrap();
    let bindings = Arc::new(FakeBindings::new());
    let target = BindingTarget::Source(source.clone());
    bindings.commit(bound(1, None, target, BindingCause::Startup, None));
    harness.gate.acquired();
    (harness, path, source, bindings)
}

/// `source`'s file as a stat names it now, under `session`.
fn named(source: &SourceId, session: &str) -> SourceId {
    source_id_for(session, &source.path).unwrap()
}

fn resume(seq: u64, old: &SourceId, new: &SourceId) -> BindingEvent {
    let target = BindingTarget::Source(new.clone());
    bound(seq, Some(old), target, BindingCause::Resume, None)
}

/// Every stored cursor on `source`'s path and inode, whatever its session or dev.
fn copies(harness: &Harness, source: &SourceId) -> usize {
    let cursors = harness.channel().cursors().cloned().collect::<Vec<_>>();
    let same = cursors
        .iter()
        .filter(|c| c.source.path == source.path && c.source.ino == source.ino);
    same.count()
}

fn halted_with(alarms: &[WriterAlarm], wanted: &str) -> bool {
    matches!(alarms.last(), Some(WriterAlarm::Halted { detail }) if detail.contains(wanted))
}

#[tokio::test(start_paused = true)]
async fn a_filled_return_to_an_empty_session_source_survives_restarts_without_reviving_its_old_hop()
{
    let (harness, path, w, bindings) = started_empty(&row("m0", "before the switch"));
    let (x_path, x) = transcript(&path, "x.jsonl", "x", b"");
    let target = BindingTarget::Source(x.clone());
    bindings.commit(bound(2, Some(&w), target, BindingCause::Clear, None));
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    append(&x_path, &row("x1", "x one"));
    polls(3).await;
    halt(stop, task).await;
    let _reboot = renumber::shift(&path, REBOOT);
    bindings.commit(resume(3, &x, &named(&w, "A")));
    for round in 0..3 {
        let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
        polls(3).await;
        assert!(!task.is_finished(), "round {round}");
        let rotation = harness.channel().rotation().unwrap();
        assert!(
            !rotation.successors.contains_key(&source_key(&w)),
            "round {round}"
        );
        let back = rotation
            .successors
            .get(&source_key(&x))
            .map(|next| &next.source);
        assert_eq!(back, Some(&w), "round {round}");
        assert_eq!(harness.channel().cursors().count(), 2, "round {round}");
        let pending = |link: &SourceLink| matches!(link.boundary, Boundary::Pending { .. });
        assert!(!rotation.links.values().any(pending), "round {round}");
        let alarms = harness.alarms.taken();
        assert!(!alarms.iter().any(|a| matches!(
            a,
            WriterAlarm::Halted { .. } | WriterAlarm::HaltedMissingSource { .. }
        )));
        assert_eq!(harness.channel().binding_checkpoint().unwrap(), Some(3));
        halt(stop, task).await;
    }
}
