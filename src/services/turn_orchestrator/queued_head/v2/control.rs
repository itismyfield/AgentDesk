//! While an actor holds a V2 owner, every queue-changing arm reaches the owner here or is refused.
//! The match has no wildcard, so a new arm cannot compile until it is classified.
use super::Ticket;
use super::*;
use crate::db::turns::TerminalOutcome;
use crate::services::turn_orchestrator::{
    CancelQueuedMessageResult, ChannelMailboxMsg as M, ChannelMailboxState,
    EnqueueInterventionResult, EnqueueRefusalReason, HasPendingSoftQueueResult,
    HydratePendingQueueResult, Intervention, RequeueInterventionResult, RestartDrainResult,
    TakeNextSoftResult,
    pending_queue_persistence::{
        pending_queue_item_from_intervention, pending_queue_item_to_intervention,
    },
};
use poise::serenity_prelude::{ChannelId, MessageId};
use source_admission::{AdmitError, Admitted, Custody};
use std::time::{Instant, SystemTime};

/// Answer of an arm the V2 owner does not serve: nothing was absorbed or moved.
const HELD: &str = "the V2 owner holds this queue; the legacy queue path is refused";

pub(in crate::services::turn_orchestrator) fn route(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    msg: M,
) -> Option<M> {
    let Some(owner) = state.queued_head.v2.as_mut() else {
        return Some(msg);
    };
    match msg {
        // Reads, turn lifecycle and injection keep the V1 path: the V1 queue is empty and every
        // V1 queue write they could attempt is refused by the legacy guard on the V2 file.
        M::Snapshot { .. }
        | M::HasActiveTurn { .. }
        | M::HasBlockingActiveTurn { .. }
        | M::CancelToken { .. }
        | M::CancelActiveTurn { .. }
        | M::CancelActiveTurnIfCurrentUnlessHerdr { .. }
        | M::CancelActiveBackgroundTurnIfCurrent { .. }
        | M::TryStartTurn { .. }
        | M::RecoveryKickoff { .. }
        | M::ClearRecoveryMarker { .. }
        | M::FinishTurn { .. }
        | M::FinishTurnIfToken { .. }
        | M::FinishTurnIfMatches { .. }
        | M::PolicyClose { .. }
        | M::ClaimPolicyTail(_)
        | M::FinishCancelledTurn { .. }
        | M::CloseIfIdle { .. }
        | M::Injection(_)
        // Forced purge keeps its guard; explicit clear enters the shared V2-capable clear path.
        | M::PurgeQueue { .. }
        | M::Clear { .. } => return Some(msg),
        M::LegacyOwedDrops { reply, .. } => { let _ = reply.send(Ok(Vec::new())); }
        #[cfg(unix)]
        M::PurgeQueueIfUnchanged(request) => request.run_v2(state, channel_id),
        #[cfg(unix)]
        M::CaptureOwnQueue(request) => request.refuse_v2(),
        #[cfg(any(test, feature = "test-support"))]
        M::HardStop { .. } | M::TurnFixture(_) => return Some(msg),
        #[cfg(any(test, feature = "test-support"))]
        M::AgeActiveTurnForTest { .. } | M::AgeInboundWaitsForTest { .. } => return Some(msg),
        #[cfg(any(test, feature = "test-support"))]
        M::AgeValveClearedDispatchForTest { .. } => return Some(msg),
        M::Enqueue {
            intervention,
            persistence,
            reply,
            ..
        } => {
            let role = persistence.dispatch_role_override;
            let _ = reply.send(enqueue(owner, &intervention, channel_id, role));
        }
        M::HasPendingSoftQueue { reply, .. } => {
            let _ = reply.send(HasPendingSoftQueueResult {
                has_pending: !owner.snapshot.items.is_empty(),
                queue_exit_events: Vec::new(),
                persistence_error: None,
            });
        }
        // Withheld, never dispatched: the owner bootstrap that starts a fresh turn is not wired.
        M::TakeNextSoft { reply, .. } => {
            let queue_len_after = owner.snapshot.items.len();
            let _ = reply.send(TakeNextSoftResult {
                selection_stale: false,
                intervention: None,
                dispatch_lease: None,
                has_more: queue_len_after > 0,
                queue_len_after,
                queue_exit_events: Vec::new(),
                persistence_error: None,
            });
        }
        M::CancelQueuedPrimaryMessage {
            message_id, reject_ambiguous, reply, ..
        } => {
            let _ = reply.send(cancel(owner, message_id, reject_ambiguous));
        }
        M::CancelQueuedByOrigin {
            origin_id, receipt_reference, reply, ..
        } => {
            let _ = reply.send(owner.cancel_queued_by_origin(&origin_id, receipt_reference.as_deref()));
        }
        M::RestartDrain { reply, .. } => {
            let _ = reply.send(RestartDrainResult {
                queued_count: owner.snapshot.items.len(),
                persistence_error: None,
            });
        }
        M::RequeueFront { reply, .. } => {
            let _ = reply.send(RequeueInterventionResult {
                enqueued: false,
                refusal_reason: None,
                queue_exit_events: Vec::new(),
                persistence_error: Some(HELD.into()),
            });
        }
        M::AbandonPendingDispatch { reply, .. } => {
            let _ = reply.send(false);
        }
        M::HydratePendingQueueFromDisk { reply, .. }
        | M::MergeRestoredQueueItems { reply, .. }
        | M::MergeRestoredDispatchMarker { reply, .. } => {
            let _ = reply.send(HydratePendingQueueResult {
                queue_len_after: owner.waiting(),
                persistence_error: Some(HELD.into()),
                ..Default::default()
            });
        }
        // Dropping the reply is the refusal its caller observes.
        #[cfg(any(test, feature = "test-support"))]
        M::ReplaceQueue { .. } => {}
    }
    None
}

fn enqueue(
    owner: &mut Owner,
    intervention: &Intervention,
    channel_id: ChannelId,
    role: Option<u64>,
) -> EnqueueInterventionResult {
    let (now, instant) = (SystemTime::now(), Instant::now());
    let item = pending_queue_item_from_intervention(intervention, channel_id, role, now, instant);
    let result = |enqueued, refusal_reason, persistence_error| EnqueueInterventionResult {
        enqueued,
        merged: false,
        refusal_reason,
        queue_exit_events: Vec::new(),
        persistence_error,
    };
    // Only a real source names one logical input, so only its Pending retries can share a receipt;
    // a synthetic id may name several inputs and keeps one custody per call.
    let real = (sources::identity(&item).sources.iter())
        .all(|s| crate::services::tui_input::input_key::is_discord_key(s.message_id));
    let mut custody = match real {
        true => Custody::with_ticket(&item, Ticket::of_sources(&item)),
        false => Custody::new(&item),
    };
    match custody.advance(owner) {
        Ok(Admitted::Queued | Admitted::RetainedOpaque) => result(true, None, None),
        // Its sources are already admitted, under this receipt or with another body.
        Ok(Admitted::Duplicate) | Err(AdmitError::Conflict(_) | AdmitError::SourceAlreadyKnown) => {
            result(
                false,
                Some(EnqueueRefusalReason::SourceIdAlreadyQueued),
                None,
            )
        }
        Err(error) => result(
            false,
            None,
            Some(format!("V2 admission refused: {error:?}")),
        ),
    }
}

/// Items behind an attempted head are untried; every original the head carries stays in custody.
pub(super) fn untried(owner: &Owner) -> usize {
    (owner.snapshot.head_injection.as_ref()).map_or(0, |head| head.members().count())
}

/// Requeues the proven-unsent retained inputs `pick` names in the snapshot a cancel or clear
/// commits, so neither leaves an original it should have taken to come back later.
fn requeued(owner: &mut Owner, pick: impl Fn(&RetainedInput) -> bool) -> SnapshotV2 {
    let mut next = owner.snapshot.clone();
    if !next.requeue_known_not_sent(pick).is_empty() && untried(owner) == 0 {
        owner.revoke_front();
    }
    next
}

/// Takes only the cancelled original; an unrelated retained input stays where it is.
pub(super) fn cancel(
    owner: &mut Owner,
    message_id: MessageId,
    reject_ambiguous: bool,
) -> CancelQueuedMessageResult {
    if reject_ambiguous
        && owner
            .cancelable_primary_counts()
            .get(&message_id.get())
            .is_some_and(|count| *count > 1)
    {
        return CancelQueuedMessageResult {
            removed: None,
            queue_exit_events: Vec::new(),
            persistence_error: Some(
                "모호한 ID: 취소 가능한 원본이 여러 개여서 단일 취소를 거절합니다.".into(),
            ),
        };
    }
    let first = untried(owner);
    let named = |entry: &RetainedInput| {
        (entry.input.members()).any(|member| member.message_id == message_id.get())
    };
    let mut next = requeued(owner, named);
    let found = next
        .items
        .iter()
        .skip(first)
        .position(|item| item.message_id == message_id.get());
    let (removed, persistence_error) = match found {
        None => (None, None),
        Some(at) => {
            if first == 0 && at <= owner.followers().len() {
                owner.revoke_front();
            }
            let item = next.take_cancelled(at + first, super::origin::now_ms());
            match owner.commit(next) {
                Ok(()) => {
                    let (now, instant) = (SystemTime::now(), Instant::now());
                    (
                        Some(pending_queue_item_to_intervention(item, now, instant)),
                        None,
                    )
                }
                Err(error) => (None, Some(error)),
            }
        }
    };
    CancelQueuedMessageResult {
        queue_exit_events: removed
            .iter()
            .cloned()
            .map(|item| {
                crate::services::turn_orchestrator::QueueExitEvent::new(
                    item,
                    crate::services::turn_orchestrator::QueueExitKind::Cancelled,
                )
            })
            .collect(),
        removed,
        persistence_error,
    }
}

impl SnapshotV2 {
    pub(super) fn take_cancelled(&mut self, index: usize, now: u64) -> PendingQueueItem {
        self.owe_queued([index], TerminalOutcome::Cancelled, now);
        let item = self.items.remove(index);
        super::effort_continue::close_dropped(
            self,
            super::effort_continue::Dropped::Only(std::slice::from_ref(&item)),
        );
        self.handoff_input_left(&sources::identity(&item));
        item
    }
}

#[cfg(test)]
#[path = "control_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "requeue_tests.rs"]
mod requeue_tests;

#[cfg(all(any(test, feature = "test-support"), unix))]
impl Owner {
    pub fn cancel_sequence_for_tests(&self) -> u64 {
        self.last_success_sequence
    }
    pub fn cancel_fault_for_tests(&mut self, before: bool) {
        self.fault = if before { Fault::Before } else { Fault::Sync };
    }
}

pub struct ClearedWaiting {
    pub queued: Vec<PendingQueueItem>,
    pub retained: Vec<PendingQueueItem>,
    pub uncertain: usize,
    pub kept: usize,
    pub continuation_cancelled: bool,
}

impl Owner {
    fn origin_index(&self, origin: &str, reference: Option<&str>) -> Result<Option<usize>, String> {
        let proof = reference.unwrap_or(origin);
        let named =
            |bind: &AdmissionBind| super::origin::origins_of(bind).any(|value| value == proof);
        let mut matches = (0..self.snapshot.items.len())
            .filter(|&index| self.snapshot.queued_binds(index).any(named));
        let first = matches.next();
        if matches.next().is_some()
            || first.is_some_and(|index| {
                self.snapshot
                    .queued_binds(index)
                    .any(|bind| !named(bind) && super::origin::origins_of(bind).next().is_some())
            })
        {
            return Err("ambiguous queued delegation origin".into());
        }
        Ok(first)
    }

    #[cfg(unix)]
    pub(crate) fn native_cancel_origin_reservation(
        &mut self,
        origin: &str,
        reference: Option<&str>,
    ) -> Result<Option<AttemptRef>, String> {
        self.recover()?;
        match self.origin_index(origin, reference)? {
            Some(index) if index < untried(self) => self.active_attempt().map(Some),
            _ => Ok(None),
        }
    }

    fn cancel_queued_by_origin(
        &mut self,
        origin: &str,
        reference: Option<&str>,
    ) -> Result<CancelQueuedMessageResult, String> {
        self.recover()?;
        let first = untried(self);
        let index = self
            .origin_index(origin, reference)?
            .filter(|at| *at >= first);
        let removed = if let Some(at) = index {
            let mut next = self.snapshot.clone();
            let item = next.take_cancelled(at, super::origin::now_ms());
            let revoke = first == 0 && at <= self.followers().len();
            self.commit(next)?;
            if revoke {
                self.revoke_front();
            }
            Some(pending_queue_item_to_intervention(
                item,
                SystemTime::now(),
                Instant::now(),
            ))
        } else {
            None
        };
        let queue_exit_events = removed
            .iter()
            .cloned()
            .map(|item| {
                crate::services::turn_orchestrator::QueueExitEvent::new(
                    item,
                    crate::services::turn_orchestrator::QueueExitKind::Cancelled,
                )
            })
            .collect();
        Ok(CancelQueuedMessageResult {
            removed,
            queue_exit_events,
            persistence_error: None,
        })
    }

    #[cfg(unix)]
    pub(crate) fn native_cancel_reservation(
        &mut self,
        selected: Option<u64>,
    ) -> Result<Option<AttemptRef>, String> {
        self.recover()?;
        let Some(head) = self.snapshot.head_injection.as_ref() else {
            return Ok(None);
        };
        if let Some(id) = selected {
            let inside = head
                .members()
                .filter(|member| member.message_id == id)
                .count();
            if inside == 0 {
                return Ok(None);
            }
            let outside = self
                .cancelable_items()
                .filter(|(member, _)| member.message_id == id)
                .count();
            if inside + outside > 1 {
                return Err(
                    "모호한 ID: 취소 가능한 원본이 여러 개여서 단일 취소를 거절합니다.".into(),
                );
            }
        }
        match head.attempt {
            Some(_) => self.active_attempt().map(Some),
            None => Ok(None),
        }
    }

    fn cancelable_items(&self) -> impl Iterator<Item = (&PendingQueueItem, bool)> {
        let queued = self
            .snapshot
            .items
            .iter()
            .skip(untried(self))
            .map(|item| (item, false));
        let retained = self
            .snapshot
            .retained_inputs
            .iter()
            .filter(|entry| super::retained::requeueable(entry, &self.snapshot.closed))
            .flat_map(|entry| entry.input.members().map(|item| (item, true)));
        queued.chain(retained)
    }

    fn cancelable_primary_counts(&self) -> std::collections::BTreeMap<u64, usize> {
        let mut counts = std::collections::BTreeMap::new();
        for (item, _) in self.cancelable_items() {
            *counts.entry(item.message_id).or_default() += 1;
        }
        counts
    }

    /// Counts all cancelable originals before text search can hide an ID collision.
    pub fn cancelable(&self) -> Vec<(PendingQueueItem, bool)> {
        let counts = self.cancelable_primary_counts();
        self.cancelable_items()
            .filter(|(item, _)| counts.get(&item.message_id) == Some(&1))
            .map(|(item, retained)| (item.clone(), retained))
            .collect()
    }

    /// Takes the claimed front and the followers its one input carried once that input finished
    /// without a provider turn; an origin waiting on them is owed `Completed`.
    pub fn complete_claimed_locally(
        &mut self,
        claimed: (&Front, u64),
        followers: usize,
    ) -> Result<(), BeforeEffect> {
        self.take_claimed(claimed, followers, TerminalOutcome::Completed)
    }

    /// Takes the same claimed input when it was refused before any provider write; an origin
    /// waiting on it is owed `Failed`, never a completion.
    pub fn fail_claimed_locally(
        &mut self,
        claimed: (&Front, u64),
        followers: usize,
    ) -> Result<(), BeforeEffect> {
        self.take_claimed(claimed, followers, TerminalOutcome::Failed)
    }

    fn take_claimed(
        &mut self,
        (front, number): (&Front, u64),
        followers: usize,
        outcome: TerminalOutcome,
    ) -> Result<(), BeforeEffect> {
        if !self.owns_claim(front, number) {
            return Err(BeforeEffect::FrontChanged);
        }
        let mut next = self.snapshot.clone();
        let taken = (1 + followers).min(next.items.len());
        next.owe_queued(0..taken, outcome, super::origin::now_ms());
        for _ in 0..taken {
            next.items.remove(0);
        }
        self.commit(next)?;
        self.revoke_front();
        Ok(())
    }

    /// Whether `clear_waiting` takes an item or retained entry, or closes a pending continuation.
    pub fn clears_anything(&self) -> bool {
        self.snapshot.items.len() > untried(self)
            || self.snapshot.retained_inputs.iter().any(clears_retained)
            || super::effort_continue::unqueued_continuation(&self.snapshot).is_some()
    }

    /// Clears waiting inputs in one commit; in-flight evidence remains available to late settlement.
    pub fn clear_waiting(&mut self) -> Result<ClearedWaiting, String> {
        let mut next = requeued(self, |_| true);
        let first = untried(self);
        let at = super::origin::now_ms();
        next.owe_queued(first..next.items.len(), TerminalOutcome::Cancelled, at);
        let queued: Vec<_> = next.items.drain(first..).collect();
        if first == 0 {
            next.handoff_fronts_left();
        }
        if first == 0 && !queued.is_empty() {
            self.revoke_front();
        }
        let (mut retained, mut owed, mut uncertain) = (Vec::new(), Vec::new(), 0);
        for entry in &mut next.retained_inputs {
            if !clears_retained(entry) {
                continue;
            }
            retained.extend(entry.input.members().cloned());
            if matches!(entry.reason, RetainedReason::Unconfirmed) {
                uncertain += entry.input.members().count();
            }
            if owes_cancelled(entry) {
                owed.push(entry.input.clone());
            }
            entry.notice.mark_cleared();
        }
        for input in owed {
            next.owe_attempt(&input, TerminalOutcome::Cancelled, at);
        }
        let continuation_cancelled =
            super::effort_continue::close_dropped(&mut next, super::effort_continue::Dropped::All);
        self.commit(next)?;
        self.project_slots();
        Ok(ClearedWaiting {
            queued,
            retained,
            uncertain,
            kept: first
                + self
                    .snapshot
                    .retained_inputs
                    .iter()
                    .filter(|entry| entry.native_held())
                    .map(|entry| entry.input.members().count())
                    .sum::<usize>(),
            continuation_cancelled,
        })
    }
}

/// A retained entry a clear takes: every one an earlier clear has not already answered.
fn clears_retained(entry: &RetainedInput) -> bool {
    !entry.native_held() && !entry.notice.is_cleared()
}

/// Only a proven-unsent attempt without an earlier terminal notice can acquire cancellation debt.
pub(super) fn owes_cancelled(entry: &RetainedInput) -> bool {
    !entry.notice.is_cleared()
        && matches!(entry.disposition, Some(RetainedDisposition::KnownNotSent))
        && entry.input.attempt.is_some()
        && !entry.notice.enqueued
        && !super::retained::permanently_refused(entry)
}
