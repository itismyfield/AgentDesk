//! Explicit clear changes the V2 owner's durable snapshot and memory in the same actor turn.
use super::super::{ClearMarker, NativeQueueClear, OriginalGroup};
use super::*;
use crate::db::turns::TerminalOutcome;
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::{
    ChannelMailboxState, ClearChannelResult, QueuePersistenceContext,
    clear_channel::{ActivePolicy, refused},
    pending_queue_item_to_intervention,
    pending_queue_persistence::{
        capture_clear_marker, clear_exact_marker, load_channel_pending_dispatch_marker_checked,
        remove_channel_pending_dispatch_marker,
    },
    release_active_turn_anchor,
};
use poise::serenity_prelude::{ChannelId, MessageId};
use std::collections::BTreeSet;

struct Cleared {
    waiting: Vec<MessageId>,
    retained: Vec<MessageId>,
    inputs: Vec<PendingQueueItem>,
}

/// Legacy and unreadable files keep their existing replacement path. A parsed V2 file always
/// clears through its owner, including the scratch state used when no mailbox is registered.
pub(in crate::services::turn_orchestrator) fn clear_channel(
    state: &mut ChannelMailboxState,
    channel: ChannelId,
    persistence: &QueuePersistenceContext,
    active: ActivePolicy,
) -> Option<ClearChannelResult> {
    let temporary = super::super::compat::ownerless(&persistence.provider);
    if temporary && state.queued_head.v2.is_some() {
        return Some(refused("queue_read_only"));
    }
    let result = clear_with_owner(state, channel, persistence, active);
    if temporary {
        state.queued_head.v2 = None;
    }
    result
}

fn clear_with_owner(
    state: &mut ChannelMailboxState,
    channel: ChannelId,
    persistence: &QueuePersistenceContext,
    active: ActivePolicy,
) -> Option<ClearChannelResult> {
    let (path, namespace) = actor::v2_queue(persistence, channel).ok()?;
    let slot = &mut state.queued_head.v2;
    let adoption = if slot.is_none() {
        let raw = std::fs::read_to_string(&path).ok()?;
        if !matches!(
            super::super::compat::inspect(&raw),
            Ok(super::super::compat::SnapshotRead::ReadOnlyV2(_))
        ) {
            return None;
        }
        Owner::adopt(path.clone(), namespace.clone()).map(|owner| *slot = Some(owner))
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
    if active == ActivePolicy::Release {
        let pending = state
            .pending_user_dispatch
            .into_iter()
            .chain(state.pending_user_dispatch_source_ids.iter().copied());
        result.persistence.not_waiting.extend(pending);
    }
    let keep = if active == ActivePolicy::Preserve {
        protected.as_slice()
    } else {
        &[]
    };
    let clear =
        |slot: &mut Option<Owner>| slot.as_mut().ok_or("no V2 owner")?.clear_all(keep, active);
    let cleared = adoption.and_then(|()| clear(slot)).or_else(|error| {
        tracing::warn!(%error, "V2 clear will readopt the queue and retry once");
        let (path, namespace) = slot.take().map_or((path, namespace), |owner| {
            (owner.path, owner.snapshot.namespace.unwrap_or_default())
        });
        *slot = Some(Owner::adopt(path, namespace)?);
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
            let (provider, token) = (&persistence.provider, persistence.token_hash.as_str());
            match load_channel_pending_dispatch_marker_checked(provider, token, channel) {
                Ok(Some((marker, _))) => {
                    discarded.extend(std::iter::once(marker.message_id));
                    discarded.extend(marker.source_message_ids.iter().copied());
                    removed.push(marker);
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(%error, "clear could not read the dispatch marker");
                    result.persistence.count_unknown = true;
                }
            }
            for item in state.intervention_queue.drain(..) {
                discarded.extend(std::iter::once(item.message_id));
                discarded.extend(item.source_message_ids.iter().copied());
                removed.push(item);
            }
            discarded.extend(state.pending_user_dispatch);
            discarded.extend(state.pending_user_dispatch_source_ids.iter().copied());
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
            state.begin_queue_clear(persistence);
            let namespace =
                crate::services::turn_orchestrator::remint_fence::namespace(persistence);
            state.remint_fence.trust_queue(&namespace);
            if result.persistence.attempt("marker_unlink", || {
                remove_channel_pending_dispatch_marker(provider, token, channel)
            }) {
                state.remint_fence.trust_marker(&namespace);
            }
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
        let inputs: Vec<_> = next
            .retained_inputs
            .iter()
            .filter(|entry| control::owes_cancelled(entry))
            .map(|entry| entry.input.clone())
            .collect();
        for input in inputs {
            next.owe_attempt(&input, TerminalOutcome::Cancelled, at);
        }
        let mut waiting: Vec<PendingQueueItem> = next.items.iter().skip(kept).cloned().collect();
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
        // An armed, protected input keeps all members and their exact attempt for late settlement.
        if active == ActivePolicy::Release {
            next.admission_binds = next.stored_binds();
        }
        next.items.truncate(kept);
        next.head_injection = head;
        next.retained_inputs.clear();
        next.unfinished_handoff = None;
        effort_continue::close_dropped(&mut next, effort_continue::Dropped::All);
        // A clear starts the next session fresh; an unsubmitted continuation is `close_dropped`'s.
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
            inputs: [waiting, retained].concat(),
        })
    }
}

fn clear_marker(
    provider: &ProviderKind,
    token: &str,
    channel: ChannelId,
) -> Result<Option<(ClearMarker, PendingQueueItem)>, String> {
    capture_clear_marker(provider, token, channel).map(|marker| {
        marker.map(|(item, digest)| {
            let identity = sources::identity(&item);
            (ClearMarker { identity, digest }, item)
        })
    })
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
        if self
            .snapshot
            .effort_restart
            .as_ref()
            .is_some_and(|intent| intent.pending().is_some())
        {
            return Err("native clear cannot capture a pending effort-restart original".into());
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
            .map(|input| key(input).ok_or("native clear reserved attempt unconfirmed"))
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
                        key(input).ok_or("native clear held attempt missing")?,
                        members,
                    );
                    if inactive(&group) {
                        if !settled.insert(group.0.attempt.nonce.clone()) {
                            return Err("native clear held original is ambiguous".into());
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
                _ => return Err("native clear cannot discard an unconfirmed retained input".into()),
            }
        }
        let marker = clear_marker(&persistence.provider, &persistence.token_hash, channel)?;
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
                marker: marker.map(|(marker, _)| marker),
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
        let (provider, token) = (&persistence.provider, persistence.token_hash.as_str());
        let mut proof = blake3::Hasher::new();
        serde_json::to_writer(&mut proof, expected).map_err(|error| error.to_string())?;
        for nonce in settled {
            serde_json::to_writer(&mut proof, nonce).map_err(|error| error.to_string())?;
        }
        let digest = proof.finalize().to_hex().to_string();
        let marker_digest = expected
            .marker
            .as_ref()
            .map(|marker| marker.digest.as_str());
        if let Some((prior, proof)) = &self.snapshot.native_clear
            && *prior == request
        {
            if proof != &digest {
                return Err("native clear removal proof changed".into());
            }
            return clear_exact_marker(provider, token, channel, marker_digest);
        }
        let (marker, marked) = clear_marker(provider, token, channel)?.unzip();
        if marker != expected.marker {
            return Err("native clear marker superseded before removal".into());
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
            next.handoff_input_left(&sources::identity(&left));
            gone.push(left);
        }
        for item in &gone {
            next.closed.refuse_replay(item, at);
        }
        if let Some(item) = marked {
            let held = next.replay_evidence(at).held;
            let identity = sources::identity(&item);
            if !(identity.sources.iter()).all(|source| held.contains(&source.message_id)) {
                next.closed.refuse_replay(&item, at);
            }
        }
        next.handoff_fronts_left();
        next.native_clear = Some((request, digest));
        self.commit(next)?;
        self.revoke_front();
        self.project_slots();
        clear_exact_marker(provider, token, channel, marker_digest)
    }
}
