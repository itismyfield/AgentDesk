//! A managed writer stops with its actor and admitted POST joined, and only then frees its channel
//! for the next writer.

use super::*;
use crate::services::tui_o::writer::host::{ManagedWriterHandle, WriterStopped, start_managed};

#[path = "restart_replay_host_tests.rs"]
mod restart_replay;

fn managed(
    harness: &Harness,
    io: &Arc<TestIo>,
    ready: &Arc<Readiness>,
) -> Vec<ManagedWriterHandle> {
    p5::set_test_root(Some(harness._runtime.path()));
    let parts = || HostParts {
        io: Arc::clone(io),
        runtime_root: Some(root(harness)),
        gate: Arc::clone(&harness.gate),
        readiness: Arc::clone(ready),
    };
    start_managed(
        ShadowProvider::Claude,
        true,
        cutover::boot_ownership(),
        parts,
    )
}

/// A hosted channel's writer, its first piece posted.
async fn hosting() -> (
    Harness,
    PathBuf,
    Arc<TestIo>,
    Arc<Readiness>,
    ManagedWriterHandle,
) {
    let (harness, path) = fresh(startup);
    harness.gate.acquired();
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    let mut writers = managed(&harness, &io, &ready);
    assert_eq!(writers.len(), 1);
    polls(3).await;
    append(&path, &row("m1", "first"));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["first"]);
    let writer = writers.pop().unwrap();
    (harness, path, io, ready, writer)
}

#[tokio::test(start_paused = true)]
async fn a_panicked_actor_never_reports_writer_stopped_or_releases_its_claim() {
    let _selected = test_override::force_candidates(&[(CHANNEL, ClaudeTui)]);
    let (harness, path, io, ready, writer) = hosting().await;
    let (panicked, witnessed) = tokio::sync::oneshot::channel();
    let panicked = Mutex::new(Some(panicked));
    *harness.port.on_post.lock().unwrap() = Some(Box::new(move || {
        panicked.lock().unwrap().take().unwrap().send(()).unwrap();
        panic!("actor POST hook panicked");
    }));
    append(&path, &row("m2", "panic"));
    tokio::time::advance(POLL_INTERVAL * 2).await;
    witnessed.await.unwrap();
    let stopped = writer.stop_and_join().await;
    assert!(
        stopped.is_err(),
        "an abnormal actor end is not WriterStopped"
    );
    assert!(ready.is_hosted(CHANNEL), "its unconfirmed end stays fenced");
    assert!(!ready.accepts(CHANNEL));
    assert!(managed(&harness, &io, &ready).is_empty());
}
