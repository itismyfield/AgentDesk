//! Channel-scoped custody of a clear from preparation through its deferred effects.
use super::{ClearPostprocess, Owner, QueueIdentity, SnapshotV2, clear_disk};
use crate::services::turn_orchestrator::{
    ChannelMailboxRegistry, ChannelMailboxState, ClearChannelResult, Intervention,
    QueuePersistenceContext,
    clear_channel::{ActivePolicy, ClearPurpose, running_turn_ids},
    clear_pending_user_dispatch, pending_queue_item_to_intervention, queued_head, remint_fence,
};
use poise::serenity_prelude::{ChannelId, MessageId};
use std::{
    sync::{Arc, Mutex},
    time::{Instant, SystemTime},
};

type Failure = (&'static str, String);
type ItemStamp = (MessageId, u64, Instant);

#[derive(Clone, Default)]
pub(in crate::services::turn_orchestrator) struct ClearSlot(Arc<Mutex<Option<PendingClear>>>);

pub(super) fn read_owner(state: &ChannelMailboxState, read: impl FnOnce(Option<&Owner>)) {
    let guard = state
        .pending_clear
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    read(
        state
            .queued_head
            .v2
            .as_ref()
            .or_else(|| guard.as_ref().map(|pending| &pending.owner)),
    );
}

impl ChannelMailboxRegistry {
    pub(in crate::services::turn_orchestrator) fn clear_slot(
        &self,
        channel: ChannelId,
    ) -> ClearSlot {
        self.pending_clears.entry(channel).or_default().clone()
    }
}

struct PendingClear {
    owner: Owner,
    plan: ClearPlan,
    normalized_bytes: String,
    queue_committed: bool,
}

struct ClearPlan {
    purpose: ClearPurpose,
    persistence: QueuePersistenceContext,
    active: ActivePolicy,
    discarded: Vec<MessageId>,
    removed_inputs: Vec<Intervention>,
    not_waiting: Vec<MessageId>,
    intervention: Vec<ItemStamp>,
    dispatch: (Option<MessageId>, Option<Instant>),
    valve: Option<(MessageId, Instant)>,
    checkpoint: Option<u64>,
}

impl ClearPlan {
    fn apply(&self, state: &mut ChannelMailboxState, owner: &mut Owner) {
        // The parked owner cannot receive a replacement grant before this plan completes.
        owner.revoke_front();
        owner.held = None;
        owner.unacknowledged.clear();
        owner.project_slots();
        state.intervention_queue.retain(|item| {
            !self
                .intervention
                .contains(&(item.message_id, item.queued_generation, item.created_at))
        });
        if self.dispatch
            == (
                state.pending_user_dispatch,
                state.pending_user_dispatch_since,
            )
        {
            clear_pending_user_dispatch(state);
        }
        if self.valve == state.recently_valve_cleared_dispatch {
            state.recently_valve_cleared_dispatch = None;
        }
        queued_head::release_for_clear(state, &self.persistence);
        if self.active == ActivePolicy::Preserve {
            state.remint_fence.note_discarded(&self.discarded);
        }
        let namespace = remint_fence::namespace(&self.persistence);
        state.remint_fence.begin_clear();
        state.remint_fence.trust_queue(&namespace);
    }
}

fn plan(
    state: &ChannelMailboxState,
    owner: &Owner,
    channel: ChannelId,
    persistence: &QueuePersistenceContext,
    active: ActivePolicy,
    purpose: ClearPurpose,
) -> Result<(ClearPlan, (String, SnapshotV2)), Failure> {
    let protected = running_turn_ids(
        state.active_user_message_id,
        &state.active_absorbed_source_ids,
    );
    let keep = if active == ActivePolicy::Preserve {
        protected.as_slice()
    } else {
        &[]
    };
    let (mut next, removed) = owner.plan_clear(keep, active);
    let (now, instant) = (SystemTime::now(), Instant::now());
    let mut removed_inputs: Vec<_> = removed
        .into_iter()
        .map(|item| pending_queue_item_to_intervention(item, now, instant))
        .collect();
    let mut discarded: Vec<_> = removed_inputs
        .iter()
        .map(QueueIdentity::of)
        .flat_map(|identity| identity.sources)
        .map(|source| MessageId::new(source.message_id))
        .collect();
    let marker = clear_disk::capture_marker(&owner.path.with_extension("dispatch"), channel)
        .map_err(|error| ("marker_read", error))?
        .filter(|(_, item)| {
            std::iter::once(item.message_id)
                .chain(item.source_message_ids.iter().copied())
                .any(|id| !keep.contains(&MessageId::new(id)))
        });
    if let Some((_, item)) = &marker {
        discarded.extend(
            std::iter::once(item.message_id)
                .chain(item.source_message_ids.iter().copied())
                .map(MessageId::new),
        );
        removed_inputs.push(pending_queue_item_to_intervention(
            item.clone(),
            now,
            instant,
        ));
    }
    let mut intervention = Vec::new();
    for item in &state.intervention_queue {
        intervention.push((item.message_id, item.queued_generation, item.created_at));
        removed_inputs.push(item.clone());
        discarded.extend(
            std::iter::once(item.message_id).chain(item.source_message_ids.iter().copied()),
        );
    }
    let mut not_waiting = protected;
    if active == ActivePolicy::Release {
        not_waiting.extend(state.pending_user_dispatch);
        not_waiting.extend(state.pending_user_dispatch_source_ids.iter().copied());
    }
    discarded.extend(state.pending_user_dispatch);
    discarded.extend(state.pending_user_dispatch_source_ids.iter().copied());
    discarded.sort_unstable();
    discarded.dedup();
    if active == ActivePolicy::Preserve {
        discarded.retain(|id| !not_waiting.contains(id));
    }
    removed_inputs.retain(|item| {
        std::iter::once(&item.message_id)
            .chain(&item.source_message_ids)
            .any(|id| discarded.binary_search(id).is_ok())
    });
    let checkpoint = purpose.checkpoint(&discarded);
    if marker.is_some() || checkpoint.is_some() {
        next.clear_postprocess = Some(ClearPostprocess {
            nonce: uuid::Uuid::new_v4(),
            marker: marker.map(|(identity, _)| identity),
            checkpoint,
        });
    }
    let plan = ClearPlan {
        purpose,
        persistence: persistence.clone(),
        active,
        discarded,
        removed_inputs,
        not_waiting,
        intervention,
        dispatch: (
            state.pending_user_dispatch,
            state.pending_user_dispatch_since,
        ),
        valve: state.recently_valve_cleared_dispatch,
        checkpoint,
    };
    let normalized = owner
        .prepare(next)
        .map_err(|error| ("queue_publish", error))?;
    Ok((plan, normalized))
}

pub(in crate::services::turn_orchestrator) fn start(
    state: &mut ChannelMailboxState,
    channel: ChannelId,
    persistence: &QueuePersistenceContext,
    active: ActivePolicy,
    purpose: ClearPurpose,
) -> Result<ClearChannelResult, Failure> {
    let owner = state
        .queued_head
        .v2
        .as_ref()
        .ok_or(("queue_publish", "no V2 owner".into()))?;
    let (mut plan, candidate) = plan(state, owner, channel, persistence, active, purpose)?;
    let slot = state.pending_clear.clone();
    let mut guard = slot.0.lock().unwrap_or_else(|error| error.into_inner());
    let owner = state
        .queued_head
        .v2
        .take()
        .expect("clear owner just checked");
    let original = plan.discarded.clone();
    let not_waiting = plan.not_waiting.clone();
    let removed_inputs = std::mem::take(&mut plan.removed_inputs);
    *guard = Some(PendingClear {
        owner,
        plan,
        normalized_bytes: candidate.0.clone(),
        queue_committed: false,
    });
    let pending = guard.as_mut().expect("clear just installed");
    let commit = pending.owner.commit_prepared(candidate);
    if let Err(error) = &commit
        && pending.owner.pending.is_none()
    {
        state.queued_head.v2 = guard.take().map(|pending| pending.owner);
        return Err(("queue_publish", error.clone()));
    }
    let mut result = ClearChannelResult::default();
    result.persistence.not_waiting = not_waiting;
    let mut recovery = finish_parked(state, channel, &mut guard);
    if recovery.is_err()
        && guard
            .as_ref()
            .is_some_and(|pending| pending.queue_committed)
    {
        recovery = finish_parked(state, channel, &mut guard);
    }
    match recovery {
        Ok(true) => {
            result.queue_drained = true;
            result.discarded_message_ids = original;
            result.removed_inputs = removed_inputs;
            if commit.is_err() {
                result.persistence.retried.push("queue_publish");
            }
        }
        Ok(false) => {
            return Err((
                "queue_publish",
                "old snapshot confirmed; transition not committed".into(),
            ));
        }
        Err((stage, error)) => {
            tracing::warn!(stage, %error, "clear recovery remains pending");
            result.persistence.failed.push(stage);
            if guard
                .as_ref()
                .is_some_and(|pending| pending.queue_committed)
            {
                result.queue_drained = true;
                result.discarded_message_ids = original;
                result.removed_inputs = removed_inputs;
            } else {
                result.persistence.count_unknown = true;
            }
        }
    }
    Ok(result)
}

pub(in crate::services::turn_orchestrator) fn finish_before(
    state: &mut ChannelMailboxState,
    channel: ChannelId,
) -> Result<(), Failure> {
    {
        let slot = state.pending_clear.clone();
        let mut guard = slot.0.lock().unwrap_or_else(|error| error.into_inner());
        if guard.is_some() {
            finish_parked(state, channel, &mut guard)?;
        }
    }
    if let Some(owner) = state.queued_head.v2.as_mut()
        && (owner.snapshot.has_clear_postprocess()
            || owner
                .pending
                .as_ref()
                .is_some_and(|(_, candidate)| candidate.has_clear_postprocess()))
    {
        if let Err(error) = owner.recover()
            && owner.pending.is_some()
        {
            return Err(("queue_postprocess", error));
        }
        clear_disk::finish(owner, channel, &state.remint_fence)?;
    }
    Ok(())
}

fn finish_parked(
    state: &mut ChannelMailboxState,
    channel: ChannelId,
    slot: &mut Option<PendingClear>,
) -> Result<bool, Failure> {
    let pending = slot.as_mut().expect("pending clear checked");
    if let Err(error) = pending.owner.recover()
        && pending.owner.pending.is_some()
    {
        let stage = if pending.queue_committed {
            "queue_postprocess"
        } else {
            "queue_publish"
        };
        return Err((stage, error));
    }
    if !pending.queue_committed && pending.owner.bytes.as_ref() == Some(&pending.normalized_bytes) {
        pending.plan.apply(state, &mut pending.owner);
        pending.queue_committed = true;
    }
    if pending.queue_committed {
        clear_disk::finish(&mut pending.owner, channel, &state.remint_fence)?;
        pending.plan.purpose.finish_memory(pending.plan.checkpoint);
    }
    let done = slot.take().expect("pending clear checked");
    state.queued_head.v2 = Some(done.owner);
    Ok(done.queue_committed)
}
