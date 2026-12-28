#![cfg(unix)]

use std::io::ErrorKind::WouldBlock;

use chrono::Utc;

use super::super::tests::{enabled, sealed};
use super::*;
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::shadow::capture::SourceCapture;
use crate::services::tui_o::shadow::{CaptureOutcome, CaptureSource};

#[test]
fn a_decided_boundary_is_never_rewritten_and_an_unowed_source_keeps_its_spool() {
    let runtime = tempfile::tempdir().unwrap();
    let path = runtime.path().join("b.jsonl");
    std::fs::write(&path, b"L1\n").unwrap();
    let source = source_id_for("s2", &path).unwrap();
    let store = enabled(runtime.path());
    let era = sealed(&store, &[7]);
    let open = || store.open_channel(&era, 7).unwrap().unwrap();
    let mut channel = open();
    channel.set_limits_for_test(1, u64::MAX);
    channel.attach_source(&source).unwrap();
    let mut capture = SourceCapture::open(source.clone(), 0).unwrap();
    for grown in [&b"L2\n"[..], b""] {
        let CaptureOutcome::Batch(batch) = capture.poll(1 << 20) else {
            panic!("capture failed");
        };
        channel
            .append_spool(&batch, &capture.prefix_hash())
            .unwrap();
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut file, grown).unwrap();
    }
    let link = |boundary| SourceLink {
        source: source.clone(),
        seq: 2,
        parent: None,
        hot_candidate: None,
        committed_at: Utc::now(),
        boundary,
    };
    let mut rotation = Rotation::default();
    let key = source_key(&source);
    let pending = Boundary::Pending {
        candidates: vec![0],
    };
    let end = channel.cursor(&source).unwrap().captured_through;
    let owed = Boundary::Owed { from: end };
    let original = link(pending.clone());
    rotation.links.insert(key.clone(), original.clone());
    channel.write_rotation(&rotation).unwrap();
    let ledger = channel.dir.join(LEDGER_FILE);
    let lock = || durable::LockedFile::try_lock(std::fs::File::open(&ledger).unwrap());
    let held = lock().unwrap();
    let spool_bytes = channel.spool_bytes();
    assert!(matches!(
        channel.close_ended_boundary(&original, end),
        Err(StoreError::Io(error)) if error.kind() == WouldBlock
    ));
    assert_eq!(channel.rotation().unwrap(), rotation);
    assert_eq!(channel.spool_bytes(), spool_bytes);
    drop(held);
    let reacquired = channel.lock_unresolved_ledger(&source).unwrap();
    assert!(matches!(lock(), Err(error) if error.kind() == WouldBlock));
    drop(reacquired);
    assert!(channel.gc_oldest_segment(&source).is_err());
    assert_eq!(channel.retained_segments(&source), 2);
    rotation.links.insert(key.clone(), link(owed.clone()));
    assert!(channel.write_rotation(&rotation).is_err());
    rotation.links.clear();
    let dropped = channel.write_rotation(&rotation);
    assert!(dropped.is_err(), "a link is never dropped");
    let mut stale = open();
    assert_eq!(stale.rotation().unwrap().links[&key].boundary, pending);
    channel.close_ended_boundary(&original, end).unwrap();
    assert_eq!(channel.rotation().unwrap().links[&key].boundary, owed);
    assert_eq!(stale.ledger().boundary_resolved(&source), None);
    let committed = std::fs::read(&ledger).unwrap();
    for writer in [&mut channel, &mut stale] {
        assert!(matches!(
            writer.close_ended_boundary(&original, end),
            Err(StoreError::Rejected(msg)) if msg == "boundary already resolved; reopen the writer"
        ));
    }
    assert_eq!(std::fs::read(&ledger).unwrap(), committed);
    let reopened = open();
    assert_eq!(reopened.ledger().boundary_resolved(&source), Some(end));
    assert_eq!(reopened.rotation().unwrap().links[&key].boundary, owed);
}
