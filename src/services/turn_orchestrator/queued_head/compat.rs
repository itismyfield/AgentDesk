//! V2 is inspectable, but is never a writable legacy queue.
use super::v2_types::SnapshotV2;
use super::*;

pub enum SnapshotRead {
    Legacy(Vec<PendingQueueItem>, Option<Box<SnapshotMeta>>),
    ReadOnlyV2(Box<SnapshotV2>),
}

impl SnapshotRead {
    pub(crate) fn unfinished_claude_handoff(&self) -> bool {
        matches!(self, Self::ReadOnlyV2(v2) if v2.unfinished_handoff.is_some())
    }
    /// Whether a V2 file still owes a pre-key source pin its history ACK.
    #[cfg(unix)]
    pub(crate) fn v2_owes_source_ack(&self) -> bool {
        matches!(self, Self::ReadOnlyV2(v2) if !v2.source_bindings.is_empty())
    }
    #[cfg(unix)]
    pub(crate) fn v2_owes_delay_notice(&self) -> bool {
        matches!(self, Self::ReadOnlyV2(v2) if !v2.hold_notices.is_empty())
    }
    /// Whether a V2 file holds input by [`SnapshotV2::holds_input`]; a legacy file never does here.
    pub(crate) fn v2_holds_input(&self) -> bool {
        matches!(self, Self::ReadOnlyV2(v2) if v2.holds_input())
    }
    pub(crate) fn holds_input(&self) -> bool {
        match self {
            Self::Legacy(items, meta) => {
                !items.is_empty()
                    || meta
                        .as_ref()
                        .is_some_and(|meta| meta.head_injection.is_some())
            }
            Self::ReadOnlyV2(v2) => v2.holds_input(),
        }
    }
}

impl SnapshotV2 {
    /// Whether this snapshot still owns input or an unsettled obligation for `message`.
    pub(crate) fn holds_source(&self, message: u64) -> bool {
        use super::v2_types::BindAt;

        let item = |item: &PendingQueueItem| {
            item.message_id == message || item.source_message_ids.contains(&message)
        };
        let names = |identity: &QueueIdentity| {
            identity.primary == message || identity.sources.iter().any(|s| s.message_id == message)
        };
        self.items.iter().any(item)
            || self.head_injection.iter().flat_map(|head| head.members()).any(item)
            || self.retained_inputs.iter().any(|entry| {
                entry.owed_to_owner() && entry.input.members().any(item)
            })
            || self.effort_restart.as_ref()
                .and_then(|intent| intent.pending())
                .is_some_and(|pending| item(&pending.original))
            || self.owed_drop_receipts.iter().any(|receipt| receipt.message_id == message)
            || self.refused_inputs.iter().any(|entry| !entry.notice.enqueued && entry.names(message))
            || self.refused_fronts.iter().any(|entry| !entry.notice.enqueued && entry.names(message))
            || self.admission_binds.iter().any(|bind| {
                matches!(&bind.at, BindAt::Attempt { identity, attempt }
                    if names(identity) && !self.retained_inputs.iter().any(|entry| entry.closes_bind(identity, attempt)))
            })
            || self.unfinished_handoff.as_ref().is_some_and(|handoff| {
                names(&handoff.original) || handoff.spender.as_ref().is_some_and(names)
            })
            || self.source_bindings.iter().any(|binding| {
                serde_json::from_value::<QueueIdentity>(binding.ticket.key["identity"].clone())
                    .map_or(true, |identity| names(&identity))
            })
    }

    /// Whether the queue holds input, including a continuation awaiting ready/admission.
    /// Settled binds and terminal identities are delivered history.
    pub(crate) fn holds_input(&self) -> bool {
        use super::v2_types::BindAt;
        let closed = |identity: &QueueIdentity, attempt: &super::v2_types::AttemptIdentity| {
            (self.retained_inputs.iter()).any(|entry| entry.closes_bind(identity, attempt))
        };
        let bound = |bind: &super::v2_types::AdmissionBind| match &bind.at {
            BindAt::Queued { .. } | BindAt::Settled { .. } => false,
            BindAt::Attempt { identity, attempt } => !closed(identity, attempt),
            BindAt::Opaque => !self.closes_opaque_bind(&bind.receipt),
        };
        !self.items.is_empty()
            || self
                .effort_restart
                .as_ref()
                .is_some_and(|intent| intent.pending().is_some())
            || !self.owed_drop_receipts.is_empty()
            || self.head_injection.is_some()
            || (self.retained_inputs.iter()).any(|entry| entry.owed_to_owner())
            || (self.refused_inputs.iter()).any(|entry| !entry.notice.enqueued)
            || (self.refused_fronts.iter()).any(|entry| !entry.notice.enqueued)
            || self.admission_binds.iter().any(bound)
    }
}

pub fn inspect(content: &str) -> Result<SnapshotRead, String> {
    let value: serde_json::Value = serde_json::from_str(content).map_err(|e| e.to_string())?;
    if value.get("version").and_then(serde_json::Value::as_u64) == Some(2) {
        let snapshot = serde_json::from_value(value).map_err(|e| e.to_string())?;
        return Ok(SnapshotRead::ReadOnlyV2(Box::new(snapshot)));
    }
    let (items, meta) = parse_snapshot(content)?;
    Ok(SnapshotRead::Legacy(items, meta.map(Box::new)))
}

pub(crate) fn ownerless(provider: &ProviderKind) -> bool {
    !adk_runtime::services::provider_hosting::provider_tui_hosting_driver_available(provider)
}

pub(crate) fn ownerless_v2_writable(provider: &ProviderKind, v2: &SnapshotV2) -> bool {
    ownerless(provider) && v2.head_injection.is_none()
}

pub(crate) fn ownerless_v2(provider: &ProviderKind, content: &str) -> Option<SnapshotV2> {
    match inspect(content) {
        Ok(SnapshotRead::ReadOnlyV2(v2)) if ownerless_v2_writable(provider, &v2) => Some(*v2),
        _ => None,
    }
}

/// The legacy save's guard: a missing file or a legacy one saves, but a file it cannot read is
/// kept, so the save never replaces a snapshot nobody read.
pub fn require_legacy_write(path: &Path) -> Result<(), String> {
    match std::fs::read(path) {
        Ok(content) => refuse_non_legacy(path, &String::from_utf8_lossy(&content)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "read {}: {error}; legacy save refused and the original file kept",
            path.display()
        )),
    }
}

fn refuse_non_legacy(path: &Path, content: &str) -> Result<(), String> {
    if content.trim_start().starts_with('{')
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(content)
        && value.get("version").and_then(serde_json::Value::as_u64) != Some(1)
    {
        return Err(format!(
            "read-only queue snapshot {}: legacy mutation refused; preserve the original file and use a V2-capable recovery binary for manual inspection",
            path.display()
        ));
    }
    Ok(())
}
