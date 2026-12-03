use super::*;
use crate::services::tui_o::store::ledger::LedgerState;
use crate::services::tui_o::writer::{
    ReaderConfig, ReplaySummary,
    rotation::{Owe, Sources},
};
use std::time::{Duration, SystemTime};

struct ReplayTouch {
    modified: Option<SystemTime>,
    records: usize,
    owed: VecDeque<Derived>,
}

impl Owe for ReplayTouch {
    fn owe(&mut self, source: &SourceId, record: &CapturedRecord, derived: Vec<Derived>) {
        self.records += 1;
        std::fs::File::open(&source.path)
            .unwrap()
            .set_modified(self.modified.unwrap_or_else(SystemTime::now))
            .unwrap();
        self.owed.owe(source, record, derived);
    }

    fn finish_replay(&mut self, ledger: &LedgerState) -> ReplaySummary {
        self.owed.finish_replay(ledger)
    }
}

fn retained() -> (Harness, PathBuf, SourceId, Arc<FakeBindings>) {
    let (h, path, source, bindings) = started(b"");
    let (mut s, mut w, mut d, mut owed) =
        reader_engine(&h, bindings.clone(), Some(ReaderConfig { dormant: true }));
    for index in 0..32 {
        append(&path, &row(&format!("m{index}"), "retained reply"));
    }
    s.capture(&mut w, &mut d, &mut owed).unwrap();
    assert_eq!(
        w.store().cursor(&source).unwrap().captured_through,
        len(&path)
    );
    (h, path, source, bindings)
}

#[test]
fn resume_time_live_replay_accepts_mtime_advanced_during_replay() {
    let (h, path, source, bindings) = retained();
    let mut s = Sources::new(CHANNEL, ShadowProvider::Claude, bindings)
        .with_readers(ReaderConfig { dormant: true });
    let sampled_before = SystemTime::now();
    let mut owed = ReplayTouch {
        modified: None,
        records: 0,
        owed: VecDeque::new(),
    };
    let result = s.resume(
        &mut h.writer(),
        &mut UnitDeriver::new(CHANNEL, ShadowProvider::Claude),
        &mut owed,
    );
    assert!(owed.records >= 32, "must really replay the retained spool");
    assert!(std::fs::metadata(path).unwrap().modified().unwrap() > sampled_before);
    assert!(
        result.is_ok(),
        "legal replay-time mtime advance: {source:?}: {result:?}"
    );
}
