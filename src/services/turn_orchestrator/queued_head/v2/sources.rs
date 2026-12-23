use super::*;
use crate::services::tui_input::human_frame::history::CAPACITY;

pub fn identity(item: &PendingQueueItem) -> QueueIdentity {
    let item = super::super::super::pending_queue_persistence::pending_queue_item_to_intervention(
        item.clone(),
        std::time::SystemTime::now(),
        std::time::Instant::now(),
    );
    QueueIdentity::of(&item)
}

impl InputAttempt {
    pub fn member_named(&self, named: &QueueIdentity) -> Option<u64> {
        let mut members = self.members();
        let member = members.find(|member| identity(member) == *named)?;
        Some(member.message_id)
    }
}

impl PreparedPayload {
    pub fn native_episode(
        &self,
        primary: u64,
    ) -> Result<Option<crate::services::tui_input::human_frame::history::v2::native::Episode>, String>
    {
        let intent: crate::services::tui_input::human_frame::history::v2::native::Intent =
            serde_json::from_value(self.attribution["native_intent"].clone())
                .map_err(|error| error.to_string())?;
        intent.episode(primary)
    }
}

impl Owner {
    pub fn native_intent(
        &self,
    ) -> Result<Option<crate::services::tui_input::human_frame::history::v2::native::Episode>, String>
    {
        let input = self
            .snapshot
            .head_injection
            .as_ref()
            .ok_or("no reserved native input")?;
        let payload = input.payload.as_ref().ok_or("no native payload")?;
        payload.native_episode(input.identity.primary)
    }

    pub(super) fn fenced(&self, item: &PendingQueueItem) -> bool {
        let wanted = identity(item);
        let mut known = self
            .snapshot
            .items
            .iter()
            .map(identity)
            .chain(
                (self.snapshot.retained_inputs.iter())
                    .flat_map(|e| e.input.members().skip(1).map(identity))
                    .chain(
                        self.snapshot
                            .retained_inputs
                            .iter()
                            .map(|e| e.input.identity.clone()),
                    ),
            )
            .chain(self.snapshot.closed.terminals().map(|e| e.identity.clone()))
            .chain(
                (self.snapshot.closed.refusals())
                    .flat_map(|e| e.members.iter().map(|m| m.identity.clone())),
            );
        known.any(|old| {
            old.sources.iter().any(|a| {
                wanted.sources.iter().any(|b| {
                    a.message_id == b.message_id
                        && crate::services::tui_input::input_key::is_discord_key(a.message_id)
                })
            })
        })
    }
}

pub(crate) fn restore(raw: &str, namespace: &str) -> Result<SnapshotV2, String> {
    let mut snapshot = match super::super::compat::inspect(raw)? {
        super::super::compat::SnapshotRead::ReadOnlyV2(snapshot) => *snapshot,
        super::super::compat::SnapshotRead::Legacy(items, meta) => {
            super::migration::legacy(items, meta)
        }
    };
    if snapshot
        .namespace
        .as_deref()
        .is_some_and(|old| old != namespace)
    {
        return Err("queue namespace mismatch".into());
    }
    for input in snapshot
        .head_injection
        .iter()
        .chain(snapshot.retained_inputs.iter().map(|entry| &entry.input))
    {
        if identity(&input.original) != input.identity {
            return Err("original source identity mismatch".into());
        }
    }
    // An unmatched reserved unit goes back to its single originals; an armed or unknown one stays held.
    if let Some(head) = &snapshot.head_injection
        && !super::front_holds(&snapshot.items, head)
    {
        if head.phase != HeadPhase::Reserved {
            return Err("active original differs from queue head".into());
        }
        let head = snapshot.head_injection.take().ok_or("head disappeared")?;
        ungroup(&mut snapshot, &head)?;
    }
    snapshot.namespace = Some(namespace.into());
    validate_source_bindings(&snapshot)?;
    // Released unarmed, every member still holds the queued bind its reserve kept.
    let released = (snapshot.head_injection).take_if(|head| head.phase == HeadPhase::Reserved);
    if let Some(attempt) = released.and_then(|head| head.attempt) {
        snapshot.drop_attempt_binds(&attempt);
    }
    Ok(snapshot)
}

fn validate_source_bindings(snapshot: &SnapshotV2) -> Result<(), String> {
    if snapshot.source_bindings.len() > CAPACITY {
        return Err("source binding debt exceeds capacity".into());
    }
    let mut keys = std::collections::HashSet::new();
    for intent in &snapshot.source_bindings {
        let key: AttemptRef =
            serde_json::from_value(intent.ticket.key.to_value()).map_err(|e| e.to_string())?;
        if !keys.insert(serde_json::to_string(&intent.ticket.key).map_err(|e| e.to_string())?)
            || intent.ticket.source.is_some()
            || key.attempt.provider != "claude"
            || !matches!(key.attempt.source, AttemptSource::PreSource { .. })
            || intent.pin.binding_seq == 0
            || intent.pin.session_id.is_empty()
            || intent.pin.owner_root.is_empty()
            || intent.selected.as_ref().is_some_and(|s| {
                !intent.ticket.key.targets(&s.target)
                    || s.provider != "claude"
                    || s.session_id != intent.pin.session_id
                    || s.transcript != intent.pin.transcript
                    || s.offset != intent.pin.offset
                    || intent.pin.file.is_some_and(|f| f != s.file)
            })
        {
            return Err("stored source binding lineage invalid".into());
        }
    }
    Ok(())
}

/// Puts an unmatched reserved unit back as single queued originals in member order, lost members
/// included; a member whose body differs from its queue copy refuses rather than guess.
fn ungroup(snapshot: &mut SnapshotV2, head: &InputAttempt) -> Result<(), String> {
    let mut front = Vec::new();
    for member in head.members() {
        let wanted = identity(member);
        match snapshot
            .items
            .iter()
            .position(|item| identity(item) == wanted)
        {
            Some(at) => {
                let kept = snapshot.items.remove(at);
                if !super::source_admission::same_original(&kept, member) {
                    return Err("a reserved member differs from its queue copy".into());
                }
                front.push(kept);
            }
            None => front.push(member.clone()),
        }
    }
    front.append(&mut snapshot.items);
    snapshot.items = front;
    snapshot.rebind_queued(head);
    Ok(())
}

impl Owner {
    pub fn prepare_history(
        &self,
        history: &crate::services::tui_input::human_frame::history::v2::Registry,
    ) -> Result<(), String> {
        let input = self
            .snapshot
            .head_injection
            .as_ref()
            .ok_or("no selected input")?;
        let namespace = self
            .snapshot
            .namespace
            .as_deref()
            .ok_or("missing namespace")?;
        if input
            .payload
            .as_ref()
            .is_some_and(|payload| payload.attribution.get("native_intent").is_some())
        {
            return Err("native channel owner required".into());
        }
        history.prepare(
            namespace,
            &serde_json::to_value(input).map_err(|e| e.to_string())?,
        )
    }
    pub fn sync_history(
        &self,
        history: &crate::services::tui_input::human_frame::history::v2::Registry,
    ) -> Result<(), String> {
        for input in self
            .snapshot
            .head_injection
            .iter()
            .chain(self.snapshot.retained_inputs.iter().map(|r| &r.input))
        {
            if input.attempt.is_some()
                && input
                    .payload
                    .as_ref()
                    .is_some_and(|payload| payload.attribution.get("native_intent").is_none())
            {
                history.prepare(
                    self.snapshot
                        .namespace
                        .as_deref()
                        .ok_or("missing namespace")?,
                    &serde_json::to_value(input).map_err(|e| e.to_string())?,
                )?;
            }
        }
        history.project(&self.json()?)
    }
}
