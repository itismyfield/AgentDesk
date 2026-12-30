use super::*;
use crate::services::tui_o::store::rotation::Boundary;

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

#[tokio::test(start_paused = true)]
async fn pending_parent_resolved_past_row_rebuilds_child_debt_once() {
    let (harness, a_path, a, bindings) = started(&prompt("a", "adopted"));
    let z = prompt("z", "unrelated");
    let r = row("r", "shared row");
    let parent_body = [z.clone(), r.clone()].concat();
    let parent_start = z.len() as u64;
    let parent_from = parent_body.len() as u64;
    let fresh = prompt("fresh", &"x".repeat(r.len()));
    let child_start = (z.len() + fresh.len()) as u64;
    assert!(parent_start < parent_from && parent_from <= child_start);
    assert_eq!(parent_from, parent_start + r.len() as u64);
    let (_, p) = transcript(&a_path, "p.jsonl", "sp", &parent_body);
    let (_, b) = transcript(&a_path, "b.jsonl", "sb", &[z, fresh, r].concat());
    let attempts = Arc::new(AtomicUsize::new(0));
    let counted = attempts.clone();
    *harness.lease.on_acquire.lock().unwrap() = Some(Box::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
    }));
    harness.lease.busy.store(true, Ordering::SeqCst);
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    bindings.commit(rotate(2, &a, &p, BindingCause::Fork));
    polls(3).await;
    assert!(matches!(boundary(&harness, &p), Boundary::Pending { .. }));
    assert_eq!(
        harness.channel().cursor(&p).unwrap().captured_through,
        parent_from
    );
    bindings.commit(rotate(3, &p, &b, BindingCause::Fork));
    polls(3).await;
    assert_eq!(
        boundary(&harness, &b),
        Boundary::Owed { from: parent_start }
    );
    assert_eq!(
        harness.channel().cursor(&b).unwrap().captured_through,
        std::fs::metadata(&b.path).unwrap().len()
    );
    assert!(
        attempts.load(Ordering::SeqCst) > 0,
        "r really reached the busy lease"
    );
    assert!(harness.port.posts().is_empty());
    assert_eq!(
        harness.channel().ledger().next_serial(),
        0,
        "no Prepared before crash"
    );
    halt(stop, task).await;
    let resolution = harness
        .store
        .seed_boundary_resolved(CHANNEL, &p, parent_from)
        .unwrap();
    assert_eq!(resolution, (p.clone(), parent_from));
    harness.lease.busy.store(false, Ordering::SeqCst);
    for _ in 0..2 {
        let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
        polls(4).await;
        assert_eq!(boundary(&harness, &p), Boundary::Owed { from: parent_from });
        assert_eq!(
            harness.port.posts(),
            ["shared row"],
            "B.r delivered exactly once"
        );
        assert_eq!(harness.channel().ledger().next_serial(), 1);
        assert!(harness.channel().ledger().unresolved().is_none());
        assert!(matches!(
            harness.channel().ledger().piece(0).unwrap().outcome,
            Some(PieceOutcome::Posted(_))
        ));
        halt(stop, task).await;
    }
}

use crate::services::tui_o::writer::rotation::{Owe, Sources};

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

#[cfg(unix)]
#[tokio::test]
async fn parent_growth_during_scan_defers_the_child_until_reclassification() {
    let first = prompt("a", "adopted");
    let shared = row("shared", "both sources");
    let fresh = row("fresh", "child only");
    let (harness, path, parent, bindings) = started(&first);
    let mut writer = harness.writer();
    let mut sources = Sources::new(CHANNEL, ShadowProvider::Claude, bindings.clone());
    let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
    let mut owed = RecordingOwe::default();
    sources
        .resume(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    sources.follow(&mut writer).unwrap();
    let from = (first.len() + shared.len()) as u64;
    let end = from + fresh.len() as u64;
    let (_, child) = transcript(
        &path,
        "child.jsonl",
        "child",
        &[first, shared.clone(), fresh].concat(),
    );
    bindings.commit(rotate(2, &parent, &child, BindingCause::Fork));
    sources.follow(&mut writer).unwrap();
    Sources::<FakeBindings>::with_boundary_pause(
        "lineage",
        move || append(&path, &shared),
        || sources.capture(&mut writer, &mut deriver, &mut owed),
    )
    .unwrap();
    assert_eq!(writer.store().cursor(&child).unwrap().captured_through, 0);
    assert_eq!(boundary(&harness, &child), Boundary::Undecided);
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    assert_eq!(boundary(&harness, &child), Boundary::Owed { from });
    assert!(owed.saw(&child, from, end));
}
