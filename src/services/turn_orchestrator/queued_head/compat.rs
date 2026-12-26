use super::v2_types::SnapshotV2;
use super::*;
use std::path::Path;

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

impl SnapshotV2 {
    #[cfg(unix)]
    pub(crate) fn v2_owes_source_ack(&self) -> bool {
        !self.source_bindings.is_empty()
    }

    #[cfg(unix)]
    pub(crate) fn v2_owes_delay_notice(&self) -> bool {
        !self.hold_notices.is_empty()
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
            || self.source_bindings.iter().any(|binding| {
                serde_json::from_value::<QueueIdentity>(binding.ticket.key.identity())
                    .map_or(true, |identity| names(&identity))
            })
    }

    /// Whether the queue holds input, including a continuation awaiting ready/admission.
    /// Settled binds and terminal identities are delivered history.
    pub fn holds_input(&self) -> bool {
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
}

pub fn inspect(content: &str) -> Result<SnapshotV2, String> {
    let value: serde_json::Value = serde_json::from_str(content).map_err(|e| e.to_string())?;
    if value.get("version").and_then(serde_json::Value::as_u64) != Some(2) {
        return Err("unsupported queue snapshot version".into());
    }
    serde_json::from_value(value).map_err(|e| e.to_string())
}

pub struct SnapshotRead(SnapshotV2);

impl SnapshotRead {
    pub fn into_items(self) -> Vec<PendingQueueItem> {
        self.0.items
    }
}

impl std::ops::Deref for SnapshotRead {
    type Target = SnapshotV2;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

pub(in crate::services::turn_orchestrator) fn read(
    path: &Path,
) -> Result<Option<SnapshotRead>, String> {
    super::super::pending_queue_persistence::queue_store::refuse_dispatch_marker(path)?;
    super::super::pending_queue_persistence::queue_store::read(path, |raw| {
        inspect(raw).map(SnapshotRead)
    })
}
