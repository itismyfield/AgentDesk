use super::*;

pub(super) const DELIVERY_RECORDS_DIR: &str = "discord_delivery_records";
pub(super) const DELIVERY_OWNER_CONTEXT_DIR: &str = "discord_delivery_owner_context";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryRecord {
    #[serde(default)]
    pub delivery_lease: Option<DurableLease>,
    #[serde(default)]
    pub delivered_frontier: Option<DeliveredCommit>,
    #[serde(default)]
    pub confirmed_deliveries: Vec<ConfirmedDeliveryReceipt>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExactJsonlSourceIdentity {
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub tmux_session_name: String,
    #[serde(default)]
    pub turn_nonce: String,
    #[serde(default)]
    pub range: (u64, u64),
    #[serde(default)]
    pub generation_mtime_ns: i64,
    #[serde(default)]
    pub offset_authority_channel_id: u64,
    #[serde(default)]
    pub delivery_channel_id: u64,
}

impl ExactJsonlSourceIdentity {
    pub(in crate::services::discord) fn is_authoritative(&self) -> bool {
        ProviderKind::from_str(&self.provider).is_some()
            && !self.tmux_session_name.is_empty()
            && !self.turn_nonce.is_empty()
            && self.range.1 > self.range.0
            && self.generation_mtime_ns != 0
            && self.offset_authority_channel_id != 0
            && self.delivery_channel_id != 0
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmedDeliveryReceipt {
    #[serde(default)]
    pub source: ExactJsonlSourceIdentity,
    #[serde(default)]
    pub delivery_channel_id: u64,
    #[serde(default)]
    pub message_id: u64,
}

impl ConfirmedDeliveryReceipt {
    pub(in crate::services::discord::outbound) fn is_authoritative(&self) -> bool {
        self.source.is_authoritative()
            && self.delivery_channel_id == self.source.delivery_channel_id
            && self.message_id != 0
    }
}

/// The offset-authority channel for a delivery channel and tmux generation.
///
/// Stored under the DELIVERY channel in its own sidecar subtree, while the
/// delivered frontier itself is stored under `watcher_owner_channel_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatcherOwnerContext {
    pub watcher_owner_channel_id: u64,
    pub tmux_session_name: String,
    pub generation_mtime_ns: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveredCommit {
    pub range: (u64, u64),
    pub generation_mtime_ns: i64,
    pub attempts: u32,
    pub panel_msg_id: Option<u64>,
    #[serde(default)]
    pub panel_channel_id: Option<u64>,
}

// ---------------------------------------------------------------------------
// Path resolution
// ---------------------------------------------------------------------------

fn delivery_records_root() -> Option<PathBuf> {
    runtime_store::runtime_root().map(|root| root.join(DELIVERY_RECORDS_DIR))
}

fn delivery_owner_context_root() -> Option<PathBuf> {
    runtime_store::runtime_root().map(|root| root.join(DELIVERY_OWNER_CONTEXT_DIR))
}

pub fn delivery_record_path(provider: &ProviderKind, channel_id: u64) -> Option<PathBuf> {
    delivery_records_root().map(|root| {
        root.join(provider.as_str())
            .join(format!("{channel_id}.json"))
    })
}

#[cfg(test)]
pub(super) fn delivery_owner_context_path_in_root(
    runtime_root: &Path,
    provider: &ProviderKind,
    channel_id: u64,
) -> PathBuf {
    runtime_root
        .join(DELIVERY_OWNER_CONTEXT_DIR)
        .join(provider.as_str())
        .join(format!("{channel_id}.json"))
}

pub(super) fn delivery_owner_context_path(
    provider: &ProviderKind,
    channel_id: u64,
) -> Option<PathBuf> {
    delivery_owner_context_root().map(|root| {
        root.join(provider.as_str())
            .join(format!("{channel_id}.json"))
    })
}

// The per-record flock lives in `runtime_store::record_lock` so engine rings below Discord share it.
pub use crate::services::discord::runtime_store::record_lock::{
    DeliveryRecordLock, lock_record_path,
};

// ---------------------------------------------------------------------------
// Store core (path-based; the public provider/channel API delegates here)
// ---------------------------------------------------------------------------

/// I3 conservative: missing OR malformed → `None`, never an `Err` a caller might
/// misread as "delivered". A torn/garbage record reads as not-yet-delivered.
pub fn read_record_at(path: &Path) -> Option<DeliveryRecord> {
    let content = fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
}
