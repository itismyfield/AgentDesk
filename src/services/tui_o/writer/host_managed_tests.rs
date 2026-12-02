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
