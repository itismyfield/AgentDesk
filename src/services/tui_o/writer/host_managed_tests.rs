//! A managed writer stops with its actor and admitted POST joined, and only then frees its channel
//! for the next writer.

use super::*;
use crate::services::tui_o::writer::host::{ManagedWriterHandle, start_managed};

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
