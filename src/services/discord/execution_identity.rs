//! Execution-identity read model for the #5071 T3 identity/fence series.
//!
//! This module is a READ MODEL: the authority for every destruction decision
//! lives downstream (T3-A1 and later), and this module only observes and
//! compares. Nothing here cancels a watcher, kills a tmux session or a process,
//! removes a registry entry, or writes any marker.
//!
//! The only backing store is the per-spawn `.spawn_nonce` marker that
//! `tmux_common::spawn_markers` already writes at each provider spawn. This slice adds
//! no durable row, no new marker file, and no new file format — it reuses
//! `read_spawn_nonce` verbatim. The `.generation` mtime identity conjunct keeps
//! its existing reader (`read_generation_file_mtime_ns`) and is deliberately
//! NOT folded in here: the T3 read model is `(tmux_session_name, spawn_nonce?)`
//! only.
//!
//! T3-A0 landed this model with no destructive consumer. T3-A1 wires the first
//! one: [`destruction_permitted_under_identity`] is the single decision point
//! the two H6 watcher-registry CAS sites consult, so `Enforce` now changes
//! runtime behaviour — but only on those two automatic paths, and only by
//! REFUSING. Nothing here cancels, kills, or removes anything itself.
//!
//! What this is NOT: an emission lease. A `Match` says the tmux session name
//! still denotes the spawn that was captured; it says nothing about a terminal
//! delivery the SAME incarnation may have in flight, and there is no shared lock
//! between the marker read and a concurrent spawn's rename.

use crate::services::session_host::resolve_session_temp_path;
use crate::services::tmux_common::spawn_markers::SPAWN_NONCE_SUFFIX;

pub(in crate::services::discord) fn read_spawn_nonce(tmux_session_name: &str) -> Option<String> {
    #[cfg(any(test, feature = "test-support"))]
    tally_spawn_nonce_read(tmux_session_name);
    let path = resolve_session_temp_path(tmux_session_name, SPAWN_NONCE_SUFFIX)?;
    let raw = std::fs::read_to_string(&path).ok()?;
    let nonce = raw.trim();
    if nonce.is_empty() {
        return None;
    }
    Some(nonce.to_string())
}

#[cfg(any(test, feature = "test-support"))]
static SPAWN_NONCE_READS_BY_SESSION: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, u64>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

#[cfg(any(test, feature = "test-support"))]
fn tally_spawn_nonce_read(tmux_session_name: &str) {
    *SPAWN_NONCE_READS_BY_SESSION
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .entry(tmux_session_name.to_string())
        .or_default() += 1;
}

// Herdr executions compare the stored hosted record, not a `.spawn_nonce` marker.
#[path = "execution_identity/herdr_observation.rs"]
pub(crate) mod herdr_observation;

/// One tmux session's execution identity as the on-disk markers describe it.
///
/// `spawn_nonce` is `None` whenever the marker is missing, unreadable, or empty
/// — the same three cases `read_spawn_nonce` folds together. A `None` is an
/// absence of evidence and is never widened into a wildcard match; see
/// [`compare_spawn_nonce`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::services::discord) struct SessionIncarnationRef {
    tmux_session_name: String,
    spawn_nonce: Option<String>,
}

impl SessionIncarnationRef {
    /// Capture the identity of `tmux_session_name` by reading the existing
    /// `.spawn_nonce` marker once. Reading is the whole operation: no marker is
    /// created, refreshed, or removed, so capturing is safe on any path.
    pub(in crate::services::discord) fn capture(tmux_session_name: &str) -> Self {
        Self {
            spawn_nonce: read_spawn_nonce(tmux_session_name),
            tmux_session_name: tmux_session_name.to_string(),
        }
    }

    pub(in crate::services::discord) fn spawn_nonce(&self) -> Option<&str> {
        self.spawn_nonce.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::tmux_common::spawn_markers::write_spawn_nonce;

    fn isolated_runtime_root() -> (tempfile::TempDir, crate::config::TestEnvVarGuard) {
        let root = tempfile::tempdir().expect("isolated runtime root");
        let env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
        (root, env)
    }

    fn unique_session(label: &str) -> String {
        format!("AgentDesk-5071-{label}-{}", uuid::Uuid::new_v4().simple())
    }

    #[cfg(unix)]
    #[test]
    fn readonly_marker_probes_never_create_sessions_or_normalize_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let (root, _env) = isolated_runtime_root();
        let name = unique_session("readonly-source");
        let marker = std::path::PathBuf::from(
            crate::services::session_host::session_temp_path_read_only(&name, SPAWN_NONCE_SUFFIX),
        );
        let sessions = marker.parent().unwrap();
        assert_eq!(read_spawn_nonce(&name), None);
        assert!(!root.path().join("runtime").exists());
        std::fs::create_dir_all(sessions).unwrap();
        std::fs::set_permissions(sessions, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(&marker, b"captured\n").unwrap();
        assert_eq!(read_spawn_nonce(&name).as_deref(), Some("captured"));
        assert_eq!(std::fs::read(&marker).unwrap(), b"captured\n");
        assert_eq!(
            std::fs::metadata(sessions).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(std::fs::read_dir(sessions).unwrap().count(), 1);
    }

    /// T3-A0 landed the read model with no destructive consumer. The compiled-in
    /// default stays `Legacy` after T3-A1 wires the first one, so an untouched
    /// config still reads no nonce and records no observation.
    #[test]
    fn execution_identity_modes_keep_a0_non_destructive() {
        assert_eq!(
            ExecutionIdentityMode::default(),
            ExecutionIdentityMode::Legacy
        );
        assert!(!ExecutionIdentityMode::Legacy.records_identity_observations());
        assert!(ExecutionIdentityMode::Observe.records_identity_observations());
        assert!(ExecutionIdentityMode::Enforce.records_identity_observations());
        assert!(!ExecutionIdentityMode::Legacy.denies_on_incarnation_mismatch());
        assert!(!ExecutionIdentityMode::Observe.denies_on_incarnation_mismatch());
        assert!(ExecutionIdentityMode::Enforce.denies_on_incarnation_mismatch());
    }
}
