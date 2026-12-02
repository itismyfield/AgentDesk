use std::sync::Arc;

use sha2::{Digest, Sha256};

use super::*;
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::store::InitSource;
use crate::services::tui_o::writer::test_support::FakeBindings;

const REBOOT: u64 = 1 << 40;

#[tokio::test(start_paused = true)]
async fn a_store_holding_two_dev_variants_of_one_file_halts_before_reading_either() {
    let mut variants = None;
    let harness = Harness::build(|root| {
        let path = root.join("t.jsonl");
        std::fs::write(&path, b"").unwrap();
        let first = source_id_for("s1", &path).unwrap();
        let second = SourceId {
            dev: first.dev ^ REBOOT,
            ..first.clone()
        };
        variants = Some((path, first.clone(), second.clone()));
        let empty = hex::encode(Sha256::digest(b""));
        [first, second]
            .into_iter()
            .map(|source_id| InitSource {
                source_id,
                delivery_start: 0,
                prefix_hash: empty.clone(),
            })
            .collect()
    });
    let (path, first, second) = variants.unwrap();
    let store = harness.channel();
    let before = [&first, &second].map(|source| store.cursor(source).unwrap().clone());
    let rotation = store.rotation().unwrap();
    drop(store);
    harness.gate.acquired();
    let bindings = Arc::new(FakeBindings::new());
    let target = BindingTarget::Source(first.clone());
    bindings.commit(bound(1, None, target, BindingCause::Startup, None));
    let (_stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
    append(&path, &row("m1", "never read"));
    polls(3).await;
    assert!(task.is_finished());
    let alarms = harness.alarms.taken();
    assert!(
        matches!(alarms.as_slice(), [WriterAlarm::Halted { detail }]
            if detail.contains("names more than one stored source")),
        "{alarms:?}"
    );
    assert!(harness.port.posts().is_empty());
    let store = harness.channel();
    for cursor in &before {
        assert_eq!(store.cursor(&cursor.source), Some(cursor));
    }
    assert_eq!(store.binding_checkpoint().unwrap(), None);
    assert!(store.rotation().unwrap().successors.is_empty());
    assert_eq!(store.rotation().unwrap(), rotation);
}
