use super::*;
use crate::services::tui_o::cutover;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::{ShadowProvider, binding_reader::source_id_for};
use crate::services::tui_o::writer::host::{self, HostParts, ManagedWriterHandle, Readiness};
use std::time::Duration;

pub(in crate::services::discord::runtime_bootstrap) struct Hosted {
    pub(in crate::services::discord::runtime_bootstrap) _root: tempfile::TempDir,
    pub(in crate::services::discord::runtime_bootstrap) ready: Arc<Readiness>,
    pub(in crate::services::discord::runtime_bootstrap) handles: Vec<ManagedWriterHandle>,
}

pub(in crate::services::discord::runtime_bootstrap) fn hosted(
    channels: &[u64],
    sourceless: &[u64],
) -> Hosted {
    let root = tempfile::tempdir().unwrap();
    let source = |channel: &u64| {
        let transcript = root.path().join(format!("{channel}.jsonl"));
        std::fs::write(&transcript, b"").unwrap();
        (
            *channel,
            source_id_for(&format!("s{channel}"), &transcript).unwrap(),
        )
    };
    let io = host::test_io::TestHost::new(channels.iter().map(source).collect::<Vec<_>>());
    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    let ready: Arc<Readiness> = Arc::default();
    let (runtime_root, readiness) = (root.path().to_path_buf(), Arc::clone(&ready));
    let held = Arc::clone(&gate);
    let parts = move || HostParts {
        io,
        runtime_root: Some(runtime_root),
        gate: held,
        readiness,
    };
    let all = |owned: &(u64, _, _)| channels.contains(&owned.0) || sourceless.contains(&owned.0);
    let owned = cutover::boot_ownership().into_iter().filter(all).collect();
    let handles = host::start_managed(ShadowProvider::Claude, true, owned, parts);
    Hosted {
        _root: root,
        ready,
        handles,
    }
}

pub(in crate::services::discord::runtime_bootstrap) async fn eventually(
    seconds: u64,
    mut done: impl FnMut() -> bool,
) -> bool {
    for _ in 0..seconds * 50 {
        if done() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    done()
}
