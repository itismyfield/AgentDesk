#[path = "turn_retirement.rs"]
pub mod turn_retirement;

use super::super::runtime_store;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

mod clear_waiting;
pub use clear_waiting::discard_legacy_waiting;
pub const PENDING_START_MAX_CLAIM_ATTEMPTS: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PendingStartState {
    /// Persisted; worker has not yet completed the claim.
    #[default]
    Waiting,
}

/// Durable ownership and source values for a deferred synthetic claim.
/// Restart restores the relay lease without resubmitting the provider prompt.
#[cfg_attr(any(test, feature = "test-support"), derive(Default))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuiDirectPendingStart {
    pub provider: String,
    pub channel_id: u64,
    pub tmux_session_name: String,
    pub prompt_text: String,
    pub anchor_message_id: u64,
    /// Lease owner (`ExternalInputRelayOwner::as_str`) captured at persist time.
    pub lease_relay_owner: String,
    /// Lease runtime kind (`RuntimeHandoffKind::as_str`), if known.
    pub lease_runtime_kind: Option<String>,
    pub lease_turn_id: Option<String>,
    pub lease_session_key: Option<String>,
    /// Restart generation at persist time (the `turn_finalizer::TurnKey`
    /// generation the claim registers under).
    pub generation: u64,
    pub created_at_ms: u64,
    pub observed_at_ms: u64,
    #[serde(default)]
    pub state: PendingStartState,
    #[serde(default)]
    pub attempt_count: u32,
    /// Source captured by an inline claim that failed before its durable save.
    /// Older deferred records still resolve the post-drain cursor at claim time.
    #[serde(default)]
    pub captured_source: Option<(String, u64)>,
    /// Codex native turn the deferred input opened, so the worker's claim starts at its record.
    #[serde(default)]
    pub native_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosted_source: Option<crate::services::tui_prompt_dedupe::hosted_source::HostedSourcePin>,
    #[serde(default)]
    pub hosted_source_checked: bool,
}

impl TuiDirectPendingStart {
    /// Stable filename key for the record (one record per anchor; a channel may
    /// briefly hold several queued anchors which all drain FIFO under the lock).
    pub fn key(&self) -> AnchorKey {
        (
            self.provider.clone(),
            self.channel_id,
            self.anchor_message_id,
        )
    }

    fn file_stem(&self) -> String {
        format!(
            "{}_{}_{}",
            self.provider, self.channel_id, self.anchor_message_id
        )
    }
}
// ---------------------------------------------------------------------------
// In-memory presence index (cheap gate probe — avoids a filesystem scan on the
// hot watcher / idle-queue paths)
// ---------------------------------------------------------------------------

pub(in crate::services::discord) type AnchorKey = (String, u64, u64);

static PRESENT: LazyLock<Mutex<HashSet<AnchorKey>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
static PRESENCE_RECONCILE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

fn present() -> std::sync::MutexGuard<'static, HashSet<AnchorKey>> {
    PRESENT.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn mark_present(key: AnchorKey) {
    present().insert(key);
}

pub fn mark_absent(key: &AnchorKey) {
    present().remove(key);
}

fn clear_present(provider: &str, channel_id: u64) {
    PRESENT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|(p, c, _)| p != provider || *c != channel_id);
}

pub fn pending_synthetic_start_present(provider: &str, channel_id: u64) -> bool {
    present()
        .iter()
        .any(|(p, c, _)| p == provider && *c == channel_id)
}

pub fn pending_synthetic_start_blocks_idle_kickoff(provider: &str, channel_id: u64) -> bool {
    if !pending_synthetic_start_present(provider, channel_id) {
        return false;
    }

    if clear_abandoned_synthetic_start_presence(provider, channel_id) {
        tracing::warn!(
            provider,
            channel_id,
            issue = "#3691",
            "idle queue gate cleared abandoned TUI-direct pending-start presence; durable record retained for restart retry"
        );
        return false;
    }

    true
}

#[cfg(any(test, feature = "test-support"))]
pub fn reset_present_for_tests() {
    present().clear();
}

pub fn root() -> Option<std::path::PathBuf> {
    runtime_store::tui_direct_pending_start_root()
}

#[cfg(unix)]
pub(in crate::services::discord) fn no_pending_channel_start(provider: &str, channel: u64) -> bool {
    if pending_synthetic_start_present(provider, channel) {
        return false;
    }
    let Some(root) = root() else {
        return false;
    };
    let prefix = format!("{provider}_{channel}_");
    match std::fs::symlink_metadata(&root) {
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        Ok(meta) => {
            meta.is_dir()
                && std::fs::read_dir(root).is_ok_and(|mut files| {
                    files.all(|entry| {
                        entry.is_ok_and(|entry| {
                            !entry
                                .file_name()
                                .as_encoded_bytes()
                                .starts_with(prefix.as_bytes())
                        })
                    })
                })
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
fn write_record(record: &TuiDirectPendingStart) -> Result<(), String> {
    let Some(root) = root() else {
        return Ok(());
    };
    let path = root.join(format!("{}.json", record.file_stem()));
    let data = serde_json::to_string_pretty(record).map_err(|e| e.to_string())?;
    runtime_store::critical_publish(
        &path,
        &data,
        runtime_store::AtomicWriteContext::new("tui_direct_pending_start")
            .provider(&record.provider)
            .channel_id(record.channel_id),
    )
}

/// Persist (or update) a pending-start record and mark it present in the
/// in-memory index. Called BEFORE any wait, immediately after the anchor/lease
/// are created.
#[cfg(any(test, feature = "test-support"))]
pub fn persist(record: &TuiDirectPendingStart) -> Result<(), String> {
    let _guard = PRESENCE_RECONCILE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if clear_waiting::cleared(&record.key()) {
        return Err("pending input superseded by clear".into());
    }
    mark_present(record.key());
    write_record(record)?;
    Ok(())
}

/// Delete a pending-start record AFTER the inflight save succeeds (or when the
/// worker gives up). Idempotent.
#[cfg(any(test, feature = "test-support"))]
pub fn delete(record: &TuiDirectPendingStart) {
    let _guard = PRESENCE_RECONCILE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    delete_locked(record);
}

fn delete_locked(record: &TuiDirectPendingStart) {
    mark_absent(&record.key());
    if let Some(root) = root() {
        let path = root.join(format!("{}.json", record.file_stem()));
        let _ = unlink_record_file(&path).map(|()| runtime_store::sync_removed(&path));
    }
}

fn unlink_record_file(path: &std::path::Path) -> std::io::Result<()> {
    std::fs::remove_file(path)
}

/// Delete the record of a turn whose output is already committed so neither its
/// live worker nor a restart restore can construct an episode for it.
pub fn retire_completed(key: AnchorKey, tmux_session_name: &str) -> bool {
    let Some(record) = records_for_channel(&key.0, key.1)
        .into_iter()
        .find(|record| record.key() == key && record.tmux_session_name == tmux_session_name)
    else {
        return false;
    };
    let _guard = PRESENCE_RECONCILE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    delete_locked(&record);
    true
}

pub fn load_all() -> Vec<TuiDirectPendingStart> {
    let Some(root) = root() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(text) = std::fs::read_to_string(&path)
            && let Ok(record) = serde_json::from_str::<TuiDirectPendingStart>(&text)
        {
            out.push(record);
        }
    }
    // P2-1: `read_dir` yields entries in an arbitrary (filesystem) order. The
    // detached workers serialize per (provider, channel) under `channel_lock`,
    // so the ORDER in which we spawn same-channel records decides which acquires
    // the lock first — i.e. the FIFO drain order after a restart. Sort by the
    // persisted observed/creation timestamps so intra-channel FIFO matches the
    // original submission order (anchor_message_id as a final monotonic
    // tiebreak — Discord snowflakes are time-ordered).
    out.sort_by(|a, b| {
        a.observed_at_ms
            .cmp(&b.observed_at_ms)
            .then(a.created_at_ms.cmp(&b.created_at_ms))
            .then(a.anchor_message_id.cmp(&b.anchor_message_id))
    });
    out
}

pub fn records_for_channel(provider: &str, channel_id: u64) -> Vec<TuiDirectPendingStart> {
    load_all()
        .into_iter()
        .filter(|record| record.provider == provider && record.channel_id == channel_id)
        .collect()
}

fn channel_records_are_abandoned_locked(provider: &str, channel_id: u64) -> bool {
    let records = records_for_channel(provider, channel_id);
    !records.is_empty()
        && records
            .iter()
            .all(|record| record.attempt_count >= PENDING_START_MAX_CLAIM_ATTEMPTS)
}

#[cfg(any(test, feature = "test-support"))]
pub fn pending_synthetic_start_abandoned(provider: &str, channel_id: u64) -> bool {
    let _guard = PRESENCE_RECONCILE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    channel_records_are_abandoned_locked(provider, channel_id)
}

pub(in crate::services::discord) fn clear_abandoned_synthetic_start_presence(
    provider: &str,
    channel_id: u64,
) -> bool {
    let _guard = PRESENCE_RECONCILE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !channel_records_are_abandoned_locked(provider, channel_id) {
        return false;
    }
    clear_present(provider, channel_id);
    true
}
