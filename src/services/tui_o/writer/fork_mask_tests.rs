use super::{codex_line, transcript};
use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider, SourceId};
use crate::services::tui_o::store::rotation::Boundary;
use crate::services::tui_o::writer::binding::{BindingCause, BindingEvent, BindingTarget};
use crate::services::tui_o::writer::pieces::{Derived, UnitDeriver};
use crate::services::tui_o::writer::rotation::{Owe, Sources};
use crate::services::tui_o::writer::test_support::transition::started;
use crate::services::tui_o::writer::test_support::{
    CHANNEL, FakeBindings, Harness, append, bound, halt, polls, row, spawn_with,
};
use std::collections::VecDeque;
use std::sync::Arc;

fn rotate(seq: u64, old: &SourceId, new: &SourceId, cause: BindingCause) -> BindingEvent {
    let target = BindingTarget::Source(new.clone());
    bound(seq, Some(old), target, cause, Some(old))
}

fn prompt(uuid: &str, text: &str) -> Vec<u8> {
    codex_line(serde_json::json!({"type": "user", "uuid": uuid, "message": {"content": text}}))
}

fn boundary(harness: &Harness, source: &SourceId) -> Boundary {
    harness
        .channel()
        .rotation()
        .unwrap()
        .link(source)
        .unwrap()
        .boundary
        .clone()
}

#[derive(Default)]
struct RecordingOwe {
    records: Vec<(SourceId, u64, u64)>,
    derived: VecDeque<Derived>,
}

impl Owe for RecordingOwe {
    fn finish_replay(
        &mut self,
        _: &crate::services::tui_o::store::ledger::LedgerState,
    ) -> crate::services::tui_o::writer::ReplaySummary {
        crate::services::tui_o::writer::ReplaySummary::default()
    }
    fn owe(&mut self, source: &SourceId, record: &CapturedRecord, derived: Vec<Derived>) {
        self.records
            .push((source.clone(), record.start, record.end));
        self.derived.extend(derived);
    }
}

impl RecordingOwe {
    fn saw(&self, source: &SourceId, start: u64, end: u64) -> bool {
        self.records.contains(&(source.clone(), start, end))
    }
}

fn observe(harness: &Harness, bindings: Arc<FakeBindings>) -> RecordingOwe {
    let mut writer = harness.writer();
    let mut sources = Sources::new(CHANNEL, ShadowProvider::Claude, bindings);
    let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
    let mut owed = RecordingOwe::default();
    sources
        .resume(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    sources.follow(&mut writer).unwrap();
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    owed
}

#[tokio::test(start_paused = true)]
async fn posted_parent_rows_are_masked_live_and_on_resume_at_the_exact_boundary() {
    for root in [true, false] {
        let prefix = prompt("prefix", &"한".repeat(500));
        let adopted = row("adopted", "before adoption");
        let (harness, a_path, a, bindings) = started(&[prefix.clone(), adopted.clone()].concat());
        let r = row("posted", "parent posted");
        let (mut stop, mut task) =
            spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
        let p = if root {
            append(&a_path, &r);
            a.clone()
        } else {
            let (_, p) = transcript(
                &a_path,
                "p.jsonl",
                "sp",
                &[prefix.clone(), r.clone()].concat(),
            );
            bindings.commit(rotate(2, &a, &p, BindingCause::Fork));
            p
        };
        polls(3).await;
        assert_eq!(harness.port.posts(), ["parent posted"]);
        assert!(harness.channel().ledger().unresolved().is_none());
        let parent_from = if root { 0 } else { prefix.len() as u64 };
        if root {
            assert!(harness.channel().rotation().unwrap().link(&p).is_none());
        } else {
            assert_eq!(boundary(&harness, &p), Boundary::Owed { from: parent_from });
        }
        halt(stop, task).await;
        let inherited = prompt("prefix", "short copy");
        let fresh = prompt("fresh", "child starts");
        let child_start = (inherited.len() + fresh.len()) as u64;
        if !root {
            let parent_start = prefix.len() as u64;
            assert!(child_start < parent_from && parent_from <= parent_start);
            assert_eq!(parent_from, parent_start);
        }
        let copied = if root {
            [r.clone(), adopted.clone()].concat()
        } else {
            r.clone()
        };
        let control = row("control", "child control");
        let child_body = [inherited.clone(), fresh, copied.clone(), control.clone()].concat();
        let (_, b) = transcript(&a_path, "b.jsonl", "sb", &child_body);
        bindings.commit(rotate(if root { 2 } else { 3 }, &p, &b, BindingCause::Fork));
        for _ in 0..2 {
            let owed = observe(&harness, bindings.clone());
            assert!(
                !owed.saw(&b, child_start, child_start + r.len() as u64),
                "posted B.r must be masked"
            );
            if root {
                let start = child_start + r.len() as u64;
                assert!(
                    !owed.saw(&b, start, start + adopted.len() as u64),
                    "adopted history follows root policy"
                );
            }
            let start = child_start + copied.len() as u64;
            assert!(
                owed.saw(&b, start, start + control.len() as u64),
                "capture/replay reached the control"
            );
        }
        (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
        polls(3).await;
        assert_eq!(harness.port.posts(), ["parent posted", "child control"]);
        halt(stop, task).await;
        (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
        polls(3).await;
        assert_eq!(
            harness.port.posts(),
            ["parent posted", "child control"],
            "restart adds no POST"
        );
        halt(stop, task).await;
    }
}

#[tokio::test(start_paused = true)]
async fn parent_spool_gc_preserves_reconstructed_mask_evidence() {
    let prefix = prompt("prefix", "adopted");
    let (harness, a_path, a, bindings) = started(&prefix);
    let r = row("r", "posted once");
    append(&a_path, &r);
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    polls(3).await;
    assert_eq!(harness.port.posts(), ["posted once"]);
    halt(stop, task).await;
    let mut store = harness.channel();
    store.gc_oldest_segment(&a).unwrap();
    assert!(
        !store.ledger().gc_segments(&a).is_empty(),
        "actual durable GC record"
    );
    let mut frames = 0;
    store.for_each_frame(&a, |_, _| frames += 1).unwrap();
    assert_eq!(frames, 0);
    drop(store);
    let fresh = prompt("fresh", "new");
    let control = prompt("control", "capture ran");
    let start = (prefix.len() + fresh.len()) as u64;
    let (_, b) = transcript(
        &a_path,
        "b.jsonl",
        "sb",
        &[prefix, fresh, r.clone(), control.clone()].concat(),
    );
    bindings.commit(rotate(2, &a, &b, BindingCause::Fork));
    let owed = observe(&harness, bindings);
    assert!(!owed.saw(&b, start, start + r.len() as u64));
    assert!(owed.saw(
        &b,
        start + r.len() as u64,
        start + r.len() as u64 + control.len() as u64
    ));
}
