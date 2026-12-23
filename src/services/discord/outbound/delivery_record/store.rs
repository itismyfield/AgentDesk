use super::*;

/// Sidecar subtree name — a sibling of `discord_inflight/` under `runtime/`.
/// MUST NOT be `discord_inflight` (that dir is the old-binary reaper's scan
/// target); the isolation proof test asserts this segment differs.
pub(super) const DELIVERY_RECORDS_DIR: &str = "discord_delivery_records";
pub(super) const DELIVERY_OWNER_CONTEXT_DIR: &str = "discord_delivery_owner_context";

/// Durable per-turn delivery record (design §4.3). Two **independent** durable
/// fields, deliberately not folded into one state machine: the lease is the
/// transient in-flight claim (cleared on release), the frontier is the
/// release-surviving delivered offset (only a `Delivered` outcome writes it).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryRecord {
    /// Live/in-flight claim. CLEARED on release (`clear_lease_at`); a leftover
    /// value after restart is the in-flight state B3 reconciles.
    #[serde(default)]
    pub delivery_lease: Option<DurableLease>,
    /// Durable mirror of `confirmed_end_offset`. SURVIVES release; only a
    /// `Delivered` outcome writes it (I2). Hydrates `confirmed_end_offset` on
    /// restart in B3 (no 0-reset).
    #[serde(default)]
    pub delivered_frontier: Option<DeliveredCommit>,
    /// Exact confirmed-delivery proofs. Unlike the monotonic frontier, these
    /// retain individual turn/range identity so a later turn advancing the
    /// frontier cannot erase the proof needed by a stale restored watcher seed.
    ///
    /// `#[serde(default)]` is deliberately fail-safe for mixed binaries: a
    /// legacy record has no receipts and therefore can never authorize seed
    /// removal. Older binaries may drop this unknown field when rewriting the
    /// sidecar; that loses dedup authority (and preserves the seed) rather than
    /// creating false delivery authority.
    #[serde(default)]
    pub confirmed_deliveries: Vec<ConfirmedDeliveryReceipt>,
}

/// Immutable JSONL coordinates shared by confirmed terminal receipts and the
/// restored-watcher seed adapter. Phase B can reuse this exact source identity
/// for subordinate assistant-text segment receipts without inventing another
/// turn/incarnation coordinate system.
///
/// Every field is serde-defaulted so partially populated newer records remain
/// readable by mixed binaries. [`ExactJsonlSourceIdentity::is_authoritative`]
/// rejects every default/missing component; compatibility must never become a
/// false delivered proof.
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

/// A confirmed Discord delivery bound to an exact immutable JSONL source.
/// `delivery_channel_id` and `message_id` identify what the user actually saw;
/// the source's `offset_authority_channel_id` identifies the record key. Those
/// channels intentionally differ for reused-watcher bridge handoffs.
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

/// The release-surviving delivered frontier (design §4.3) — the durable mirror
/// of `confirmed_end_offset`. Written only after a confirmed Discord POST and
/// the identity-gated inline advance (I1), never the removed pre-sink Part(a)
/// write. `generation_mtime_ns` guards the #1270 rotation-vs-respawn watermark.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveredCommit {
    pub range: (u64, u64),
    pub generation_mtime_ns: i64,
    pub attempts: u32,
    /// #3610 (Phase B PR-1): the durable TERMINAL ANCHOR — the Discord message id
    /// terminal-replace edited in place (the assistant response `current_msg_id`).
    pub panel_msg_id: Option<u64>,
    /// #3610 (Phase B PR-1b): the channel `panel_msg_id` lives in. The frontier is
    /// KEYED by the offset-authority channel (`watcher_owner_channel_id`), which the
    /// bridge cutover can resolve DIFFERENTLY from the edit-target channel the anchor
    /// message belongs to (a recovered/reused-watcher bridge edits its own dispatch
    /// channel while leasing on the resolved owner channel — terminal_controller_cutover
    /// `Channel split`). PR-2's re-post must therefore know WHICH channel to edit, not
    /// just which message. `#[serde(default)]` keeps PR-1 records (no field) and any
    /// pre-#3610 record forward/backward compatible. Same-channel callers (sink,
    /// watcher) set this to their single channel; null = no anchor recorded.
    #[serde(default)]
    pub panel_channel_id: Option<u64>,
}

// ---------------------------------------------------------------------------
// Path resolution
// ---------------------------------------------------------------------------

/// `runtime/discord_delivery_records/` — the sidecar root, a sibling of
/// `discord_inflight/`. `None` when the runtime root is unavailable.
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
