#[path = "input_notice_source_tests.rs"]
mod input_notice_projection;
use super::*;
use crate::services::tui_o::store::rotation::Boundary;

use crate::services::tui_o::store::spool::source_key;
use crate::services::tui_o::writer::rotation::{Owe, Sources};
#[path = "tool_card_fork_tests.rs"]
mod tool_cards;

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
async fn repeated_parent_identity_after_owed_start_masks_the_child_copy() {
    let inherited = row("r", "shared");
    let (harness, a_path, a, bindings) = started(&inherited);
    let parent_new = prompt("parent-new", "new");
    let parent_from = inherited.len() as u64;
    let (_, p) = transcript(
        &a_path,
        "p.jsonl",
        "sp",
        &[inherited.clone(), parent_new, inherited.clone()].concat(),
    );
    bindings.commit(rotate(2, &a, &p, BindingCause::Fork));
    observe(&harness, bindings.clone());
    assert_eq!(boundary(&harness, &p), Boundary::Owed { from: parent_from });
    let fresh = prompt("child-new", "new");
    let control = prompt("control", "capture ran");
    let start = (inherited.len() + fresh.len()) as u64;
    let (_, b) = transcript(
        &a_path,
        "b.jsonl",
        "sb",
        &[inherited.clone(), fresh, inherited.clone(), control.clone()].concat(),
    );
    bindings.commit(rotate(3, &p, &b, BindingCause::Fork));
    let owed = observe(&harness, bindings);
    assert!(!owed.saw(&b, start, start + inherited.len() as u64));
    assert!(owed.saw(
        &b,
        start + inherited.len() as u64,
        start + inherited.len() as u64 + control.len() as u64
    ));
}
