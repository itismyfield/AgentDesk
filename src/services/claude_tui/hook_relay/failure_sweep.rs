use super::{
    FAILURE_MARKER_TTL_SECS, HookRelayFailureMarker, failure_marker_subdir, is_failure_marker_path,
    marker_is_stale, unlink_failure_marker,
};
use chrono::{DateTime, TimeDelta, Utc};
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tokio::task::JoinHandle;

const LOG_BATCH_SIZE: usize = 64;

fn sweep_failure_markers(root: &Path, provider: &str, now: DateTime<Utc>) -> usize {
    let marker_dir = root.join(failure_marker_subdir(provider));
    let entries = match std::fs::read_dir(&marker_dir) {
        Ok(entries) => entries,
        Err(error) => {
            if error.kind() != ErrorKind::NotFound {
                tracing::warn!(%provider, dir = %marker_dir.display(), %error, "hook relay failure sweep could not read marker directory");
            }
            return 0;
        }
    };
    let mut aged = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !is_failure_marker_path(&path) || !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        // Unparseable markers cannot be drained. Expire them by file modification time.
        let Ok(marker) = serde_json::from_slice::<HookRelayFailureMarker>(&bytes) else {
            let modified = entry.metadata().and_then(|meta| meta.modified());
            if modified.is_ok_and(|at| {
                now.signed_duration_since(DateTime::<Utc>::from(at))
                    > TimeDelta::seconds(FAILURE_MARKER_TTL_SECS)
            }) {
                aged.push(path);
            }
            continue;
        };
        if marker.provider == provider && marker_is_stale(&marker, now) {
            aged.push(path);
        }
    }

    let count = aged.len();
    if count > 0 {
        tracing::warn!(%provider, dir = %marker_dir.display(), count, "sweeping aged tui hook relay failure markers");
    }
    for batch in aged.chunks(LOG_BATCH_SIZE) {
        let filenames: Vec<_> = batch.iter().filter_map(|path| path.file_name()).collect();
        tracing::warn!(%provider, ?filenames, "discarding aged tui hook relay failure markers");
    }
    for path in aged {
        remove_reported_marker(&path);
    }
    count
}

pub fn sweep_due(
    root: PathBuf,
    provider: &'static str,
    now: DateTime<Utc>,
) -> Option<JoinHandle<usize>> {
    static LAST_SWEEPS: Mutex<BTreeMap<PathBuf, DateTime<Utc>>> = Mutex::new(BTreeMap::new());

    {
        // Provider loops can share a marker directory. Claim its sweep before scheduling file I/O.
        let marker_dir = root.join(failure_marker_subdir(provider));
        let mut last = LAST_SWEEPS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if last
            .get(&marker_dir)
            .is_some_and(|previous| now.signed_duration_since(*previous) < TimeDelta::hours(1))
        {
            return None;
        }
        last.insert(marker_dir, now);
    }

    Some(tokio::task::spawn_blocking(move || {
        sweep_failure_markers(&root, provider, now)
    }))
}

pub(super) fn forget_logged(path: &Path, marker: Option<&HookRelayFailureMarker>, why: &str) {
    tracing::warn!(
        path = %path.display(),
        provider = marker.map(|marker| marker.provider.as_str()),
        event = marker.map(|marker| marker.event.as_str()),
        session_id = marker.map(|marker| marker.session_id.as_str()),
        why,
        "discarding tui hook relay failure marker"
    );
    remove_reported_marker(path);
}

pub(super) fn remove_drained_marker(path: &Path, marker: &HookRelayFailureMarker) {
    tracing::info!(
        filename = ?path.file_name().unwrap_or(path.as_os_str()),
        provider = %marker.provider,
        event = %marker.event,
        session_id = %marker.session_id,
        "draining tui hook relay failure marker"
    );
    remove_reported_marker(path);
}

fn remove_reported_marker(path: &Path) {
    if let Err(error) = unlink_failure_marker(path)
        && error.kind() != ErrorKind::NotFound
    {
        tracing::warn!(path = %path.display(), %error, "could not remove tui hook relay failure marker");
    }
}
