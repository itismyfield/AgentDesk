//! V2 is inspectable, but is never a writable legacy queue.
use super::v2_types::SnapshotV2;
use super::*;

#[derive(Default)]
pub struct V2HeldSources {
    pub owed: Vec<u64>,
    pub delivered: Vec<u64>,
}

impl SnapshotV2 {
    pub fn held_sources(&self) -> V2HeldSources {
        let ids = |item: &PendingQueueItem| match item.source_message_ids.as_slice() {
            [] => vec![item.message_id],
            ids => ids.to_vec(),
        };
        let attempted = self.head_injection.iter().flat_map(|input| input.members());
        let mut owed: Vec<u64> = self.items.iter().chain(attempted).flat_map(ids).collect();
        let mut delivered = Vec::new();
        for entry in &self.retained_inputs {
            let held = if entry.owed_to_owner() {
                &mut owed
            } else {
                &mut delivered
            };
            held.extend(entry.input.members().flat_map(ids));
        }
        let settled = self.closed.terminals();
        let refused = self.closed.refusals().flat_map(|r| &r.members);
        let settled = (settled.map(|terminal| &terminal.identity))
            .chain(refused.map(|member| &member.identity))
            .flat_map(|identity| identity.sources.iter().map(|s| s.message_id));
        delivered.extend(settled);
        delivered.retain(|id| !owed.contains(id));
        V2HeldSources { owed, delivered }
    }
}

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
            || self.closed.refusals().any(|entry| !entry.notice.enqueued && entry.names(message))
            || self.admission_binds.iter().any(|bind| {
                matches!(&bind.at, BindAt::Attempt { identity, attempt }
                    if names(identity) && !self.retained_inputs.iter().any(|entry| entry.closes_bind(identity, attempt)))
            })
            || self.unfinished_handoff.as_ref().is_some_and(|handoff| {
                names(&handoff.original) || handoff.spender.as_ref().is_some_and(names)
            })
            || self.source_bindings.iter().any(|binding| {
                serde_json::from_value::<QueueIdentity>(binding.ticket.key.identity())
                    .map_or(true, |identity| names(&identity))
            })
    }

    /// Whether the queue holds input, including a continuation awaiting ready/admission.
    /// Settled binds and terminal identities are delivered history.
    pub(crate) fn holds_input(&self) -> bool {
        !self.items.is_empty()
            || self
                .effort_restart
                .as_ref()
                .is_some_and(|intent| intent.pending().is_some())
            || !self.owed_drop_receipts.is_empty()
            || self.head_injection.is_some()
            || (self.retained_inputs.iter()).any(|entry| entry.owed_to_owner())
            || (self.closed.refusals()).any(|entry| !entry.notice.enqueued)
            || self.has_open_bind()
    }

    fn has_open_bind(&self) -> bool {
        use super::v2_types::BindAt;
        let closed = |identity: &QueueIdentity, attempt: &super::v2_types::AttemptIdentity| {
            (self.retained_inputs.iter()).any(|entry| entry.closes_bind(identity, attempt))
        };
        let bound = |bind: &super::v2_types::AdmissionBind| match &bind.at {
            BindAt::Queued { .. } | BindAt::Slot { .. } | BindAt::Settled { .. } => false,
            BindAt::Attempt { identity, attempt } => !closed(identity, attempt),
            BindAt::Opaque => !self.closes_opaque_bind(&bind.receipt),
        };
        self.admission_binds.iter().any(bound)
    }

    pub(crate) fn held_input_summary(&self) -> String {
        let retained = &self.retained_inputs;
        let unsent_notices = retained
            .iter()
            .filter(|entry| !entry.notice.enqueued)
            .count()
            + self
                .closed
                .refusals()
                .filter(|entry| !entry.notice.enqueued)
                .count();
        format!(
            "queued={} head_attempt={} open_bind={} unsent_notices={unsent_notices} retained={} retained_owed={} effort_pending={} owed_drop_receipts={}",
            self.items.len(),
            self.head_injection.is_some(),
            self.has_open_bind(),
            retained.len(),
            retained
                .iter()
                .filter(|entry| entry.owed_to_owner())
                .count(),
            self.effort_restart
                .as_ref()
                .is_some_and(|intent| intent.pending().is_some()),
            self.owed_drop_receipts.len()
        )
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ChannelQueueSnapshotV1 {
    version: u32,
    items: Vec<PendingQueueItem>,
    #[serde(flatten)]
    meta: SnapshotMeta,
}

pub fn snapshot_json(
    items: Vec<PendingQueueItem>,
    meta: Option<&SnapshotMeta>,
) -> serde_json::Result<String> {
    let Some(meta) = meta.cloned() else {
        return serde_json::to_string_pretty(&items);
    };
    serde_json::to_string_pretty(&ChannelQueueSnapshotV1 {
        version: 1,
        items,
        meta,
    })
}

pub fn inspect(content: &str) -> Result<SnapshotRead, String> {
    let value: serde_json::Value = serde_json::from_str(content).map_err(|e| e.to_string())?;
    if value.is_array() {
        return serde_json::from_value(value)
            .map(|items| SnapshotRead::Legacy(items, None))
            .map_err(|e| e.to_string());
    }
    if value.get("version").and_then(serde_json::Value::as_u64) == Some(2) {
        return serde_json::from_value(value)
            .map(SnapshotRead::ReadOnlyV2)
            .map_err(|e| e.to_string());
    }
    let snapshot: ChannelQueueSnapshotV1 =
        serde_json::from_str(content).map_err(|e| e.to_string())?;
    if snapshot.version != 1 {
        return Err(format!(
            "unsupported queue snapshot version {}",
            snapshot.version
        ));
    }
    if let Some(head) = &snapshot.meta.head_injection {
        let first = snapshot
            .items
            .first()
            .ok_or("reserved snapshot has no head")?;
        head.validate_original(first)?;
    }
    Ok(SnapshotRead::Legacy(
        snapshot.items,
        Some(Box::new(snapshot.meta)),
    ))
}
pub(in crate::services::turn_orchestrator) fn read(
    path: &Path,
) -> Result<Option<SnapshotRead>, String> {
    super::super::pending_queue_persistence::queue_store::read(path, inspect)
}

pub(crate) fn ownerless(provider: &ProviderKind) -> bool {
    !adk_runtime::services::provider_hosting::provider_tui_hosting_driver_available(provider)
}

pub(crate) fn ownerless_v2_writable(provider: &ProviderKind, v2: &SnapshotV2) -> bool {
    ownerless(provider) && v2.head_injection.is_none()
}

pub fn require_legacy_write(path: &Path) -> Result<(), String> {
    match read(path)? {
        Some(SnapshotRead::ReadOnlyV2(_)) => {
            Err(format!("{} is a read-only V2 queue", path.display()))
        }
        _ => Ok(()),
    }
}
