use super::HookRelayFailureMarker;
use chrono::{DateTime, Utc};
use std::path::{Path, PathBuf};
use tokio::task::JoinHandle;

fn sweep_failure_markers(_root: &Path, _provider: &str, _now: DateTime<Utc>) -> usize {
    0
}

pub(crate) fn sweep_due(
    root: PathBuf,
    provider: &'static str,
    now: DateTime<Utc>,
) -> Option<JoinHandle<usize>> {
    Some(tokio::task::spawn_blocking(move || {
        sweep_failure_markers(&root, provider, now)
    }))
}

pub(super) fn forget_logged(_path: &Path, _marker: Option<&HookRelayFailureMarker>, _why: &str) {}
