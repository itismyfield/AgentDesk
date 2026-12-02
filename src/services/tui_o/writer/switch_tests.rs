use crate::services::tui_o::shadow::capture::SourceCapture;
use std::path::Path;

use crate::services::tui_o::shadow::{
    CaptureOutcome, CaptureSource, MAX_READ_BYTES, ShadowProvider, SourceId,
};
use crate::services::tui_o::store::rotation::{Boundary, Rotation, SourceLink};
use crate::services::tui_o::store::spool::source_key;
use crate::services::tui_o::store::{CURSOR_DIR, ChannelStore};
use crate::services::tui_o::writer::test_support::transition::transcript;
use crate::services::tui_o::writer::test_support::{append, halt, polls, row, spawn_with};
use chrono::Utc;

use super::{owned_source, rotate};

/// Spools what `source` holds past its cursor. `lag` restores the cursor file, as a crash between
/// the frame and the cursor write leaves it.
fn spool(store: &mut ChannelStore, store_dir: &Path, source: &SourceId, lag: bool) {
    let dir = store_dir.join(CURSOR_DIR);
    let cursor = dir.join(format!("{}.json", source_key(source)));
    let before = std::fs::read(&cursor).ok();
    let from = store.cursor(source).unwrap().captured_through;
    let mut capture = SourceCapture::open(source.clone(), from).unwrap();
    let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
        panic!("capture failed");
    };
    store.append_spool(&batch, &capture.prefix_hash()).unwrap();
    match (lag, before) {
        (false, _) => {}
        (true, Some(before)) => std::fs::write(&cursor, before).unwrap(),
        (true, None) => std::fs::remove_file(&cursor).unwrap(),
    }
}

fn link(source: &SourceId, seq: u64, parent: Option<&SourceId>, boundary: Boundary) -> SourceLink {
    SourceLink {
        source: source.clone(),
        seq,
        parent: parent.cloned(),
        hot_candidate: None,
        committed_at: Utc::now(),
        boundary,
    }
}

/// The last durable write before a crash while the A→B bind at seq 2 is applied and captured.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
enum Crash {
    Link,
    Cursor,
    Checkpoint,
    OldFrame,
    OldCursor,
    NewFrame,
    NewCursor,
}

#[tokio::test(start_paused = true)]
async fn a_crash_after_each_durable_write_of_a_rotation_resumes_without_loss_or_reorder() {
    use Crash::*;
    for crash in [
        Link, Cursor, Checkpoint, OldFrame, OldCursor, NewFrame, NewCursor,
    ] {
        let channel = 960_125_806;
        let (harness, a_path, a, bindings) = owned_source(channel, &row("m0", "before the switch"));
        let store_dir = harness
            ._runtime
            .path()
            .join("o_store")
            .join(channel.to_string());
        append(&a_path, &row("m1", "old tail"));
        let (b_path, b) = transcript(&a_path, "b.jsonl", "s2", &row("n1", "new first"));
        bindings.commit(rotate(channel, 2, &a, &b));
        let mut store = harness.channel();
        store.set_binding_checkpoint(1).unwrap();
        let mut rotation = Rotation::default();
        let owed = Boundary::Owed { from: 0 };
        rotation
            .links
            .insert(source_key(&b), link(&b, 2, None, owed));
        rotation.successors.insert(source_key(&a), b.clone().into());
        store.write_rotation(&rotation).unwrap();
        if crash >= Cursor {
            store.attach_source(&b).unwrap();
        }
        if crash >= Checkpoint {
            store.set_binding_checkpoint(2).unwrap();
        }
        if crash >= OldFrame {
            spool(&mut store, &store_dir, &a, crash == OldFrame);
        }
        if crash >= NewFrame {
            let store = &mut harness.channel();
            spool(store, &store_dir, &b, crash == NewFrame);
        }
        drop(store);
        let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
        polls(3).await;
        assert_eq!(harness.port.posts(), ["old tail", "new first"], "{crash:?}");
        assert_eq!(harness.alarms.taken(), [], "{crash:?}");
        let store = harness.channel();
        assert_eq!(store.binding_checkpoint().unwrap(), Some(2), "{crash:?}");
        let b_len = std::fs::metadata(&b_path).unwrap().len();
        assert_eq!(
            store.cursor(&b).unwrap().captured_through,
            b_len,
            "{crash:?}"
        );
        halt(stop, task).await;
    }
}
