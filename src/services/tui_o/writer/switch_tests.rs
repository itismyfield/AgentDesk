use std::path::Path;

use super::*;
use crate::services::tui_o::store::CURSOR_DIR;
use crate::services::tui_o::store::rotation::{Boundary, Rotation, SourceLink};
use crate::services::tui_o::store::spool::source_key;
use crate::services::tui_o::writer::binding::BindingLog;
use crate::services::tui_o::writer::switch::{Excluded, begin_era_checked};
use crate::services::tui_prompt_dedupe::binding_events as p5;

fn init(channel: u64, sources: &[&SourceId]) -> Initialized {
    let init_source = |source: &&SourceId| InitSource {
        source_id: (*source).clone(),
        delivery_start: 0,
        prefix_hash: hex::encode(Sha256::digest(b"")),
    };
    Initialized {
        policy_parent: None,
        channel,
        sources: sources.iter().map(init_source).collect(),
        initial_anchor: 100,
        build_digest: "b".into(),
        at: Utc::now(),
    }
}

/// Points the P5 log at `root` for this thread and writes `lines` as channel 7's log.
fn p5_log(root: &Path, lines: &[Vec<u8>]) {
    p5_log_on(CHANNEL, root, lines);
}

fn p5_log_on(channel: u64, root: &Path, lines: &[Vec<u8>]) {
    p5::set_test_root(Some(root));
    let dir = root.join(p5::BINDING_EVENTS_DIR);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{channel}.log"));
    std::fs::write(path, lines.concat()).unwrap();
}

/// Spools what `source` holds past its cursor. `lag` restores the cursor file, as a crash between
/// the frame and the cursor write leaves it.
pub(super) fn spool(store: &mut ChannelStore, runtime: &Path, source: &SourceId, lag: bool) {
    let dir = runtime
        .join("o_store")
        .join(CHANNEL.to_string())
        .join(CURSOR_DIR);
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

pub(super) fn link(
    source: &SourceId,
    seq: u64,
    parent: Option<&SourceId>,
    boundary: Boundary,
) -> SourceLink {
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
async fn a_restart_replays_the_replaced_source_before_the_source_bound_back() {
    let (harness, a_path, a, bindings) = started(&row("m0", "before the switch"));
    let runtime = a_path.parent().unwrap().to_path_buf();
    let (b_path, b) = transcript(&a_path, "b.jsonl", "s2", &row("n1", "b first"));
    bindings.commit(rotate(2, &a, &b, BindingCause::Clear));
    bindings.commit(rotate(3, &b, &a, BindingCause::Resume));
    let mut store = harness.channel();
    let mut rotation = Rotation::default();
    let owed = Boundary::Owed { from: 0 };
    rotation
        .links
        .insert(source_key(&b), link(&b, 2, None, owed));
    rotation.successors.insert(source_key(&b), a.clone().into());
    store.write_rotation(&rotation).unwrap();
    store.attach_source(&b).unwrap();
    store.set_binding_checkpoint(3).unwrap();
    append(&b_path, &row("n2", "b tail"));
    spool(&mut store, &runtime, &b, false);
    append(&a_path, &row("m1", "a resumed"));
    spool(&mut store, &runtime, &a, false);
    drop(store);
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
    polls(3).await;
    assert_eq!(harness.port.posts(), ["b first", "b tail", "a resumed"]);
    assert_eq!(harness.alarms.taken(), []);
    halt(stop, task).await;
}
