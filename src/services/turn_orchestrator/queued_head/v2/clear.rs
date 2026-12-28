use super::super::{NativeQueueClear, OriginalGroup};
use super::*;
use crate::db::turns::TerminalOutcome;
use crate::domain::ids::{ChannelId, MessageId};
use crate::services::turn_orchestrator::{
    ChannelMailboxState, ClearChannelResult, QueuePersistenceContext,
    clear_channel::{ActivePolicy, refused},
    pending_queue_item_to_intervention,
    pending_queue_persistence::refuse_dispatch_marker,
    release_active_turn_anchor,
};
use std::collections::BTreeSet;

struct Cleared {
    waiting: Vec<MessageId>,
    retained: Vec<MessageId>,
    inputs: Vec<PendingQueueItem>,
}

pub(in crate::services::turn_orchestrator) fn clear_channel(
    state: &mut ChannelMailboxState,
    channel: ChannelId,
    persistence: &QueuePersistenceContext,
    active: ActivePolicy,
) -> Option<ClearChannelResult> {
    let Ok((path, namespace)) = actor::v2_queue(persistence, channel) else {
        return Some(refused("queue_read_only"));
    };
    if let Err(error) = refuse_dispatch_marker(&path) {
        tracing::warn!(%error, "V2 clear refused");
        return Some(refused("queue_read_only"));
    }
    let slot = &mut state.queued_head.v2;
    let adoption = if slot.is_none() {
        match super::super::compat::read(&path) {
            Ok(None) => return None,
            Ok(Some(_)) => {
                Owner::adopt(path.clone(), namespace.clone()).map(|owner| *slot = Some(owner))
            }
            Err(error) => {
                tracing::warn!(%error, "V2 clear refused");
                return Some(refused("queue_read_only"));
            }
        }
    } else {
        Ok(())
    };
    state.last_persistence = Some(persistence.clone());
    let mut result = ClearChannelResult::default();
    if slot.as_ref().is_some_and(Owner::needs_native_clear) {
        return Some(refused("native_input"));
    }
    let protected = crate::services::turn_orchestrator::clear_channel::running_turn_ids(
        state.active_user_message_id,
        &state.active_absorbed_source_ids,
    );
    result.persistence.not_waiting = protected.clone();
    let keep = if active == ActivePolicy::Preserve {
        protected.as_slice()
    } else {
        &[]
    };
    let clear =
        |slot: &mut Option<Owner>| slot.as_mut().ok_or("no V2 owner")?.clear_all(keep, active);
    let cleared = adoption.and_then(|()| clear(slot)).or_else(|error| {
        if slot.as_ref().is_some_and(|owner| owner.pending.is_some()) {
            return Err(error);
        }
        tracing::warn!(%error, "V2 clear will retry once");
        if slot.is_none() {
            *slot = Some(Owner::adopt(path, namespace)?);
        }
        let discarded = clear(slot)?;
        result.persistence.retried.push("queue_publish");
        Ok::<Cleared, String>(discarded)
    });
    match cleared {
        Ok(Cleared {
            waiting: mut discarded,
            mut retained,
            inputs,
        }) => {
            let (now, instant) = (std::time::SystemTime::now(), std::time::Instant::now());
            let mut removed: Vec<_> = (inputs.into_iter())
                .map(|item| pending_queue_item_to_intervention(item, now, instant))
                .collect();
            retained.retain(|id| !discarded.contains(id));
            discarded.extend(&retained);
            discarded.sort_unstable();
            discarded.dedup();
            if active == ActivePolicy::Preserve {
                let running: Vec<_> = state
                    .queued_head
                    .v2
                    .iter()
                    .flat_map(|owner| owner.snapshot.head_injection.iter())
                    .flat_map(|head| head.members())
                    .flat_map(|item| sources::identity(item).sources)
                    .map(|source| MessageId::new(source.message_id))
                    .collect();
                discarded.retain(|id| !running.contains(id));
                result
                    .persistence
                    .not_waiting
                    .retain(|id| !discarded.contains(id));
                state.remint_fence.note_discarded(&discarded);
            }
            removed.retain(|item| {
                (std::iter::once(&item.message_id).chain(&item.source_message_ids))
                    .any(|id| discarded.contains(id))
            });
            result.removed_inputs = removed;
            result.discarded_message_ids = discarded;
            result.retained_message_ids = retained;
        }
        Err(error) => {
            tracing::warn!(%error, "V2 clear could not commit; nothing was discarded");
            result.persistence.failed.push("queue_publish");
            result.persistence.count_unknown = true;
        }
    }
    if active == ActivePolicy::Release {
        result.removed_token =
            release_active_turn_anchor(state, channel, Some(&persistence.provider));
    }
    Some(result)
}

impl Owner {
    pub fn has_native_held(&self) -> bool {
        self.snapshot
            .retained_inputs
            .iter()
            .any(RetainedInput::native_held)
    }

    pub fn holds_native_group(&self, (key, members): &OriginalGroup) -> bool {
        self.snapshot.retained_inputs.iter().any(|entry| {
            entry.native_held() && key.matches(&entry.input) && entry.input.same_members(members)
        })
    }

    pub fn holds_only_native_group(&self, group: &OriginalGroup) -> bool {
        if self.pending.is_some() || !self.holds_native_group(group) {
            return false;
        }
        let (key, members) = group;
        let mut remaining = self.snapshot.clone();
        remaining.retained_inputs.retain(|entry| {
            !(entry.native_held() && key.matches(&entry.input) && entry.input.same_members(members))
        });
        remaining.admission_binds.retain(|bind| {
            !matches!(&bind.at, BindAt::Attempt { identity, attempt }
                if *attempt == key.attempt && members.contains(identity))
        });
        !remaining.holds_input()
    }

    fn needs_native_clear(&self) -> bool {
        self.has_native_held()
            || self
                .snapshot
                .head_injection
                .as_ref()
                .is_some_and(InputAttempt::has_native_intent)
    }

    fn clear_all(
        &mut self,
        protected: &[MessageId],
        active: ActivePolicy,
    ) -> Result<Cleared, String> {
        self.recover()?;
        if self.needs_native_clear() {
            return Err("clear requires native owner".into());
        }
        let mut next = self.snapshot.clone();
        let at = origin::now_ms();
        let head = next.head_injection.take().filter(|head| {
            head.phase != HeadPhase::Reserved
                && head.members().all(|item| {
                    sources::identity(item)
                        .sources
                        .iter()
                        .all(|source| protected.contains(&MessageId::new(source.message_id)))
                })
        });
        let kept = head.as_ref().map_or(0, |head| head.members().count());
        if let Some(input) = self
            .snapshot
            .head_injection
            .as_ref()
            .filter(|head| head.phase == HeadPhase::Reserved)
        {
            next.owe_attempt(input, TerminalOutcome::Cancelled, at);
        }
        next.owe_queued(
            control::untried(self)..next.items.len(),
            TerminalOutcome::Cancelled,
            at,
        );
        for entry in self
            .snapshot
            .retained_inputs
            .iter()
            .filter(|entry| control::owes_cancelled(entry))
        {
            next.owe_attempt(&entry.input, TerminalOutcome::Cancelled, at);
        }
        if active == ActivePolicy::Release {
            next.admission_binds = next.stored_binds();
        }
        let mut waiting = next.items.split_off(kept.min(next.items.len()));
        let retained: Vec<PendingQueueItem> = next
            .retained_inputs
            .iter()
            .flat_map(|entry| entry.input.members())
            .cloned()
            .collect();
        if let Some(pending) = next
            .effort_restart
            .as_ref()
            .and_then(|intent| intent.pending())
        {
            waiting.push(pending.original.clone());
        }
        next.head_injection = head;
        next.retained_inputs.clear();
        effort_continue::close_dropped(&mut next, effort_continue::Dropped::All);
        if let Some(intent) = next.effort_restart.as_mut()
            && intent.pending().is_none()
        {
            intent.cancelled = true;
        }
        next.admission_binds.retain(|bind| match &bind.at {
            BindAt::Settled { .. } => true,
            BindAt::Slot { index, .. } => active == ActivePolicy::Release && *index >= kept,
            BindAt::Attempt { identity, attempt } => {
                next.head_injection.as_ref().is_some_and(|head| {
                    head.members()
                        .any(|item| sources::identity(item) == *identity)
                        && head.attempt.as_ref() == Some(attempt)
                })
            }
            _ => false,
        });
        self.commit(next)?;
        self.revoke_front();
        self.held = None;
        self.unacknowledged.clear();
        self.project_slots();
        let ids = |items: &[PendingQueueItem]| {
            (items.iter().map(sources::identity))
                .flat_map(|identity| identity.sources)
                .map(|source| MessageId::new(source.message_id))
                .collect()
        };
        Ok(Cleared {
            waiting: ids(&waiting),
            retained: ids(&retained),
            inputs: waiting.into_iter().chain(retained).collect(),
        })
    }
}

impl NativeQueueClear {
    pub(in crate::services::turn_orchestrator) fn captures(&self, group: &OriginalGroup) -> bool {
        self.retained.contains(group)
    }
}

impl Owner {
    pub fn capture_native_clear(
        &mut self,
        persistence: &QueuePersistenceContext,
        channel: ChannelId,
        inactive: impl Fn(&OriginalGroup) -> bool,
    ) -> Result<(NativeQueueClear, BTreeSet<String>), String> {
        self.recover()?;
        self.inspect_native_clear(persistence, channel, inactive)
            .map_err(|(_, error)| error)
    }

    pub fn idle_clear_block(
        &self,
        persistence: &QueuePersistenceContext,
        channel: ChannelId,
    ) -> Option<&'static str> {
        let queue_status = Some((self.waiting(), self.snapshot.holds_input()));
        let (queue, _) = match self.inspect_native_clear(persistence, channel, |_| true) {
            Ok(capture) => capture,
            Err((reason, _)) => return Some(reason),
        };
        super::super::idle_clear_block(
            queue_status,
            false,
            false,
            queue.sources(true).next().is_some(),
            queue.marker.is_some(),
            queue.reservation().is_some(),
        )
    }

    fn inspect_native_clear(
        &self,
        persistence: &QueuePersistenceContext,
        channel: ChannelId,
        inactive: impl Fn(&OriginalGroup) -> bool,
    ) -> Result<(NativeQueueClear, BTreeSet<String>), (&'static str, String)> {
        if self.pending.is_some() {
            return Err(("v2_queue", "native clear queue save unconfirmed".into()));
        }
        if self
            .snapshot
            .effort_restart
            .as_ref()
            .is_some_and(|intent| intent.pending().is_some())
        {
            return Err((
                "originals",
                "native clear cannot capture a pending effort-restart original".into(),
            ));
        }
        let head = self.snapshot.head_injection.as_ref();
        let key = |input: &InputAttempt| {
            Some(AttemptRef {
                identity: input.identity.clone(),
                attempt: input.attempt.clone()?,
            })
        };
        let reservation = head
            .filter(|input| input.phase == HeadPhase::Reserved)
            .map(|input| {
                key(input).ok_or((
                    "reservations",
                    "native clear reserved attempt unconfirmed".into(),
                ))
            })
            .transpose()?;
        let protected = head
            .filter(|_| reservation.is_none())
            .map_or(0, |head| head.members().count());
        let (mut retained, mut unattempted, mut settled) =
            (Vec::new(), Vec::new(), BTreeSet::new());
        for entry in &self.snapshot.retained_inputs {
            let input = &entry.input;
            let members = input.members().map(sources::identity).collect();
            match &entry.disposition {
                Some(RetainedDisposition::NativeHeld) => {
                    let group = (
                        key(input)
                            .ok_or(("originals", "native clear held attempt missing".into()))?,
                        members,
                    );
                    if inactive(&group) {
                        if !settled.insert(group.0.attempt.nonce.clone()) {
                            return Err((
                                "originals",
                                "native clear held original is ambiguous".into(),
                            ));
                        }
                        retained.push(group);
                    }
                }
                _ if entry.notice.is_cleared() => {}
                Some(RetainedDisposition::KnownNotSent | RetainedDisposition::OpaqueUnsent) => {
                    match key(input) {
                        Some(key) => retained.push((key, members)),
                        None => unattempted.push((input.identity.clone(), members)),
                    }
                }
                _ => {
                    return Err((
                        "originals",
                        "native clear cannot discard an unconfirmed retained input".into(),
                    ));
                }
            }
        }
        let (path, _) =
            actor::v2_queue(persistence, channel).map_err(|error| ("v2_queue", error))?;
        refuse_dispatch_marker(&path).map_err(|error| ("markers", error))?;
        Ok((
            NativeQueueClear {
                originals: self
                    .snapshot
                    .items
                    .iter()
                    .skip(protected)
                    .map(sources::identity)
                    .collect(),
                reservation,
                retained,
                marker: None,
                unattempted,
            },
            settled,
        ))
    }

    pub fn remove_native_clear(
        &mut self,
        persistence: &QueuePersistenceContext,
        channel: ChannelId,
        request: uuid::Uuid,
        expected: &NativeQueueClear,
        settled: &BTreeSet<String>,
    ) -> Result<(), String> {
        self.recover()?;
        refuse_dispatch_marker(&actor::v2_queue(persistence, channel)?.0)?;
        if expected.marker.is_some() {
            return Err("native clear queue proof unsupported".into());
        }
        let mut proof = blake3::Hasher::new();
        serde_json::to_writer(&mut proof, expected).map_err(|error| error.to_string())?;
        for nonce in settled {
            serde_json::to_writer(&mut proof, nonce).map_err(|error| error.to_string())?;
        }
        let digest = proof.finalize().to_hex().to_string();
        if let Some((prior, proof)) = &self.snapshot.native_clear
            && *prior == request
        {
            if proof != &digest {
                return Err("native clear removal proof changed".into());
            }
            return Ok(());
        }
        let mut next = self.snapshot.clone();
        let at = origin::now_ms();
        let mut gone = Vec::new();
        if let Some(input) = next.head_injection.take_if(|input| {
            let captured = expected.originals.iter().take(input.members().count());
            input.phase == HeadPhase::Reserved
                && input.members().map(sources::identity).eq(captured.cloned())
        }) {
            next.owe_attempt(&input, TerminalOutcome::Cancelled, at);
            if let Some(attempt) = &input.attempt {
                next.drop_attempt_binds(attempt);
            }
        }
        if next.head_injection.is_some() && expected.reservation.is_some() {
            return Err("native clear reservation changed".into());
        }
        let protected = (next.head_injection.as_ref()).map_or(0, |input| input.members().count());
        let indices = expected
            .originals
            .iter()
            .map(|wanted| {
                let mut found = next
                    .items
                    .iter()
                    .enumerate()
                    .skip(protected)
                    .filter(|(_, item)| sources::identity(item) == *wanted);
                let index = found.next().ok_or("native clear original changed")?.0;
                if found.next().is_some() {
                    return Err("native clear original ambiguous");
                }
                Ok(index)
            })
            .collect::<Result<Vec<_>, _>>()?;
        if !indices.windows(2).all(|pair| pair[0] < pair[1]) {
            return Err("native clear original order changed".into());
        }
        for index in indices.into_iter().rev() {
            next.owe_queued(index..index + 1, TerminalOutcome::Cancelled, at);
            gone.push(next.items.remove(index));
        }
        for (key, members) in &expected.retained {
            let held = settled.contains(&key.attempt.nonce);
            let index = next
                .retained_inputs
                .iter()
                .position(|entry| {
                    (if held {
                        entry.native_held()
                    } else {
                        matches!(entry.disposition, Some(RetainedDisposition::KnownNotSent))
                    }) && key.matches(&entry.input)
                        && entry.input.same_members(members)
                })
                .ok_or("native clear retained original changed")?;
            if held {
                source_admission::settle_binds(&mut next, key, at);
                next.retained_inputs.remove(index);
                next.deliver_hold_notices(members);
                for member in members {
                    if !next
                        .closed
                        .terminals()
                        .any(|receipt| &receipt.identity == member)
                    {
                        next.closed.0.push(ClosedEntry::Terminal(TerminalIdentity {
                            identity: member.clone(),
                            settled_at_ms: at,
                            native_attempt: None,
                        }));
                    }
                }
            } else {
                let entry = &mut next.retained_inputs[index];
                let debt = control::owes_cancelled(entry).then(|| entry.input.clone());
                gone.extend(entry.input.members().cloned());
                entry.notice.mark_cleared();
                if let Some(debt) = debt {
                    next.owe_attempt(&debt, TerminalOutcome::Cancelled, at);
                }
            }
        }
        for (identity, members) in &expected.unattempted {
            let at = next
                .retained_inputs
                .iter()
                .position(|entry| {
                    matches!(
                        entry.disposition,
                        Some(RetainedDisposition::KnownNotSent | RetainedDisposition::OpaqueUnsent)
                    ) && entry.input.attempt.is_none()
                        && entry.input.identity == *identity
                        && entry.input.same_members(members)
                })
                .ok_or("native clear unattempted original changed")?;
            let left = next.retained_inputs.remove(at).input.original;
            let body = source_admission::original_digest(&left);
            next.admission_binds.retain(|bind| {
                !matches!(bind.at, BindAt::Opaque) || !bind.receipt.ends_with(&format!(":{body}"))
            });
            gone.push(left);
        }
        for item in &gone {
            next.closed.refuse_replay(item, at);
        }
        next.native_clear = Some((request, digest));
        self.commit(next)?;
        self.revoke_front();
        self.project_slots();
        Ok(())
    }
}
