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
        let value = &input
            .payload
            .as_ref()
            .ok_or("no native payload")?
            .attribution["native_intent"];
        let intent: crate::services::tui_input::human_frame::history::v2::native::Intent =
            serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
        intent.episode(input.identity.primary)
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
            .chain(
                self.snapshot
                    .terminal_identities
                    .iter()
                    .map(|e| e.identity.clone()),
            )
            .chain(
                (self.snapshot.refused_inputs.iter())
                    .flat_map(|e| e.members.iter().map(|m| m.identity.clone())),
            )
            .chain(
                (self.snapshot.refused_fronts.iter())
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

pub(super) fn restore(raw: &str, namespace: &str) -> Result<SnapshotV2, String> {
    restore_queue(raw, namespace, false)
}

pub(super) fn restore_queue(
    raw: &str,
    namespace: &str,
    reverting: bool,
) -> Result<SnapshotV2, String> {
    let mut snapshot = match super::super::compat::inspect(raw)? {
        super::super::compat::SnapshotRead::ReadOnlyV2(snapshot) => *snapshot,
        super::super::compat::SnapshotRead::Legacy(items, meta) if !reverting => {
            super::migration::legacy(items, meta)
        }
        _ => return Err("activated native queue has no V2 state".into()),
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
    let displaced = snapshot
        .head_injection
        .as_ref()
        .is_some_and(|head| !super::front_holds(&snapshot.items, head));
    if reverting {
        if snapshot.namespace.as_deref() != Some(namespace) || displaced {
            return Err("activated native queue custody changed".into());
        }
        validate_source_bindings(&snapshot)?;
        return Ok(snapshot);
    }
    // An unmatched reserved unit goes back to its single originals; an armed or unknown one stays held.
    if let Some(head) = &snapshot.head_injection
        && displaced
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
    snapshot
        .head_injection
        .take_if(|head| head.phase == HeadPhase::Reserved);
    Ok(snapshot)
}

fn validate_source_bindings(snapshot: &SnapshotV2) -> Result<(), String> {
    if snapshot.source_bindings.len() > CAPACITY {
        return Err("source binding debt exceeds capacity".into());
    }
    let mut keys = std::collections::HashSet::new();
    for intent in &snapshot.source_bindings {
        let key: AttemptRef =
            serde_json::from_value(intent.ticket.key.clone()).map_err(|e| e.to_string())?;
        if !keys.insert(serde_json::to_string(&intent.ticket.key).map_err(|e| e.to_string())?)
            || intent.ticket.source.is_some()
            || key.attempt.provider != "claude"
            || !matches!(key.attempt.source, AttemptSource::PreSource { .. })
            || intent.pin.binding_seq == 0
            || intent.pin.session_id.is_empty()
            || intent.pin.owner_root.is_empty()
            || intent.selected.as_ref().is_some_and(|s| {
                s.target != intent.ticket.key["attempt"]["target"]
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
        history.prepare(
            namespace,
            &serde_json::to_value(input).map_err(|e| e.to_string())?,
        )?;
        if let Some(value) = input
            .payload
            .as_ref()
            .and_then(|p| p.attribution.get("native_intent"))
        {
            use crate::services::tui_input::human_frame::history::v2::native::Intent;
            let intent: Intent =
                serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
            let key = serde_json::json!({"identity":input.identity,"attempt":input.attempt});
            if key["attempt"]["provider"] != "claude" {
                return Err("native intent requires Claude".into());
            }
            history.prepare_native_intent(
                namespace,
                &key,
                input.original.channel_id.ok_or("native channel missing")?,
                &intent,
            )?;
        }
        Ok(())
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn bind_source(
        &mut self,
        key: &super::AttemptRef,
        source: &crate::services::tui_input::human_frame::history::v2::Source,
        history: &crate::services::tui_input::human_frame::history::v2::Registry,
    ) -> Result<(), String> {
        let encoded = serde_json::to_value(key).map_err(|e| e.to_string())?;
        source.validate(&encoded)?;
        let mut next = self.snapshot.clone();
        let input = if next.head_injection.as_ref().is_some_and(|h| key.matches(h)) {
            next.head_injection.as_mut().ok_or("head disappeared")?
        } else {
            &mut next
                .retained_inputs
                .iter_mut()
                .find(|r| key.matches(&r.input))
                .ok_or("stale source bind")?
                .input
        };
        let value = serde_json::to_value(source).map_err(|e| e.to_string())?;
        if input
            .resolved_source
            .as_ref()
            .is_some_and(|old| *old != value)
        {
            return Err("source already bound".into());
        }
        input.resolved_source = Some(value);
        self.commit(next)?;
        history.bind(
            self.snapshot
                .namespace
                .as_deref()
                .ok_or("missing namespace")?,
            &encoded,
            source,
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
            if input.attempt.is_some() && input.payload.is_some() {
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
