use super::*;
use crate::db::turns::TerminalOutcome;
use crate::domain::ids::MessageId;
use crate::services::provider::CancelToken;
use crate::services::turn_orchestrator::{
    CancelQueuedMessageResult, ChannelMailboxMsg as M, ChannelMailboxState, QueueExitEvent,
    QueueExitKind, QueuedCancelTarget, RestartDrainResult,
    pending_queue_persistence::pending_queue_item_to_intervention,
};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

const AMBIGUOUS_ID: &str = "같은 ID로 취소할 수 있는 원본이 여러 개라 하나만 취소할 수 없어요.";

pub(in crate::services::turn_orchestrator) fn route(
    state: &mut ChannelMailboxState,
    msg: M,
) -> Option<M> {
    let Some(owner) = state.queued_head.v2.as_mut() else {
        return Some(msg);
    };
    match msg {
        M::CancelQueuedPrimaryMessage { target, reply, .. } => {
            let result = if matches!(target, QueuedCancelTarget::Unchanged(..))
                && state.cancel_token.is_some()
            {
                CancelQueuedMessageResult::default()
            } else {
                cancel(owner, target)
            };
            let _ = reply.send(result);
        }
        M::RestartDrain { reply, .. } => {
            let _ = reply.send(RestartDrainResult {
                queued_count: owner.snapshot.items.len(),
                persistence_error: None,
            });
        }
        other => return Some(other),
    }
    None
}

pub(super) fn untried(owner: &Owner) -> usize {
    (owner.snapshot.head_injection.as_ref()).map_or(0, |head| head.members().count())
}

pub(super) fn attempted(owner: &Owner) -> usize {
    let head = owner.snapshot.head_injection.as_ref();
    match head.is_some_and(|head| head.phase == HeadPhase::Reserved) && owner.pending.is_none() {
        true => 0,
        false => untried(owner),
    }
}

impl ChannelMailboxHandle {
    pub async fn user_stop_target(
        &self,
        source: (u64, u64),
    ) -> Result<(Option<Arc<CancelToken>>, Vec<QueueExitEvent>), String> {
        self.own_turn(move |state| {
            if state.cancel_token.is_none()
                && let Some(owner) = state.queued_head.v2.as_mut()
                && let Some(id) = owner.stoppable_front(source)
            {
                let result = cancel(owner, QueuedCancelTarget::SingleSelection(id));
                if let Some(error) = result.persistence_error {
                    return Err(error);
                }
                if let Some(reason) = result.refused {
                    return Err(reason.into());
                }
                return Ok((None, result.queue_exit_events));
            }
            let current = state.active_user_message_id.map(MessageId::get) == Some(source.0);
            Ok((state.cancel_token.clone().filter(|_| current), Vec::new()))
        })
        .await
    }
}

fn requeued(owner: &mut Owner, pick: impl Fn(&RetainedInput) -> bool) -> SnapshotV2 {
    let mut next = owner.snapshot.clone();
    if !next.requeue_known_not_sent(pick).is_empty() && untried(owner) == 0 {
        owner.revoke_front();
    }
    next
}

pub(super) fn cancel(owner: &mut Owner, target: QueuedCancelTarget) -> CancelQueuedMessageResult {
    let failed = |error| CancelQueuedMessageResult {
        persistence_error: Some(error),
        ..Default::default()
    };
    let (message_id, reject_ambiguous) = match target {
        QueuedCancelTarget::FirstMatch(id) => (id, false),
        QueuedCancelTarget::SingleSelection(id) => (id, true),
        QueuedCancelTarget::Unchanged(id, expected) => {
            if !owner.routed_items().is_ok_and(|(snapshot, _)| {
                blake3::hash(snapshot.as_bytes()).as_bytes() == &expected
            }) {
                return CancelQueuedMessageResult::default();
            }
            (id, true)
        }
        QueuedCancelTarget::Origin(origin) => match owner.message_of(&origin, attempted(owner)) {
            Some(id) => (MessageId::new(id), true),
            None => return CancelQueuedMessageResult::default(),
        },
    };
    if reject_ambiguous
        && owner
            .cancelable_primary_counts()
            .get(&message_id.get())
            .is_some_and(|count| *count > 1)
    {
        return CancelQueuedMessageResult {
            refused: Some(AMBIGUOUS_ID),
            ..Default::default()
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
    let Some(at) = found else {
        return CancelQueuedMessageResult::default();
    };
    if first == 0 && at <= owner.followers().len() {
        owner.revoke_front();
    }
    let item = next.take_cancelled(at + first);
    if let Err(error) = owner.commit(next) {
        return failed(error);
    }
    let removed = pending_queue_item_to_intervention(item, SystemTime::now(), Instant::now());
    CancelQueuedMessageResult {
        queue_exit_events: vec![QueueExitEvent::new(
            removed.clone(),
            QueueExitKind::Cancelled,
        )],
        removed: Some(removed),
        ..Default::default()
    }
}

impl SnapshotV2 {
    pub(super) fn take_cancelled(&mut self, index: usize) -> PendingQueueItem {
        self.owe_queued([index], TerminalOutcome::Cancelled, super::origin::now_ms());
        let item = self.items.remove(index);
        super::effort_continue::close_dropped(
            self,
            super::effort_continue::Dropped::Only(std::slice::from_ref(&item)),
        );
        item
    }
}

#[cfg(test)]
#[path = "control_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "requeue_tests.rs"]
mod requeue_tests;

enum ClaimEnd {
    Terminal(TerminalOutcome),
    BindingMismatch(String),
    HandOff,
    Transfer,
    Joined(bool),
}

use ClaimEnd::Terminal;

#[cfg(all(any(test, feature = "test-support"), unix))]
impl Owner {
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
    fn stoppable_front(&self, source: (u64, u64)) -> Option<MessageId> {
        let front = self.front()?;
        let item = &front.1;
        let held = self.front_claim.as_ref().or(self.front_grant.as_ref());
        if (item.message_id, item.queued_generation) != source
            || !self.person_at(0)
            || !item.is_message()
            || item
                .queued_execution()
                .is_some_and(|ctx| ctx["source"] == "handoff")
            || held.is_some_and(|held| !is_front(held, &front))
        {
            return None;
        }
        Some(MessageId::new(item.message_id))
    }

    #[cfg(unix)]
    pub(crate) fn native_cancel_reservation(
        &mut self,
        selected: Option<u64>,
    ) -> Result<Option<AttemptRef>, String> {
        self.recover()?;
        let head = self.snapshot.head_injection.as_ref();
        let Some(head) = head.filter(|head| head.phase == HeadPhase::Reserved) else {
            return Ok(None);
        };
        if let Some(id) = selected {
            let inside = head
                .members()
                .filter(|member| member.message_id == id)
                .count();
            let outside = self
                .cancelable_behind(untried(self))
                .filter(|(member, _)| member.message_id == id)
                .count();
            if (inside, outside) != (1, 0) {
                return Ok(None);
            }
        }
        match head.attempt {
            Some(_) => self.active_attempt().map(Some),
            None => Ok(None),
        }
    }

    #[cfg(unix)]
    pub fn release_cancelled(&mut self, selected: Option<u64>) -> Result<(), String> {
        match self.native_cancel_reservation(selected)? {
            Some(key) => self.release_reserved(&key).map(drop),
            None => Ok(()),
        }
    }

    fn cancelable_items(&self) -> impl Iterator<Item = (&PendingQueueItem, bool)> {
        self.cancelable_behind(attempted(self))
    }

    fn cancelable_behind(&self, first: usize) -> impl Iterator<Item = (&PendingQueueItem, bool)> {
        let queued = self
            .snapshot
            .items
            .iter()
            .skip(first)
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

    pub fn cancelable(&self) -> Vec<(PendingQueueItem, bool)> {
        let counts = self.cancelable_primary_counts();
        self.cancelable_items()
            .filter(|(item, _)| counts.get(&item.message_id) == Some(&1))
            .map(|(item, retained)| (item.clone(), retained))
            .collect()
    }

    pub fn complete_claimed_locally(
        &mut self,
        claimed: (&Front, u64),
        followers: usize,
    ) -> Result<(), BeforeEffect> {
        self.take_claimed(claimed, followers, Terminal(TerminalOutcome::Completed))
    }

    pub fn fail_claimed_locally(
        &mut self,
        claimed: (&Front, u64),
        followers: usize,
    ) -> Result<(), BeforeEffect> {
        self.take_claimed(claimed, followers, Terminal(TerminalOutcome::Failed))
    }

    pub fn reject_bound(
        &mut self,
        claimed: (&Front, u64),
        origin: String,
    ) -> Result<(), BeforeEffect> {
        self.take_claimed(claimed, 0, ClaimEnd::BindingMismatch(origin))
    }

    pub fn cancel_claimed_locally(
        &mut self,
        claimed: (&Front, u64),
        followers: usize,
    ) -> Result<(), BeforeEffect> {
        self.take_claimed(claimed, followers, Terminal(TerminalOutcome::Cancelled))
    }

    pub fn hand_off_claimed(
        &mut self,
        claimed: (&Front, u64),
        followers: usize,
    ) -> Result<(), BeforeEffect> {
        self.take_claimed(claimed, followers, ClaimEnd::HandOff)
    }

    pub fn transfer_claimed(&mut self, claimed: (&Front, u64)) -> Result<(), BeforeEffect> {
        self.transfer_claimed_inputs(claimed, 0)
    }

    pub fn transfer_claimed_inputs(
        &mut self,
        claimed: (&Front, u64),
        followers: usize,
    ) -> Result<(), BeforeEffect> {
        self.take_claimed(claimed, followers, ClaimEnd::Transfer)
    }

    pub fn joined_claimed(
        &mut self,
        claimed: (&Front, u64),
        transfer: bool,
    ) -> Result<(), BeforeEffect> {
        self.take_claimed(claimed, 0, ClaimEnd::Joined(transfer))
    }

    fn take_claimed(
        &mut self,
        (front, number): (&Front, u64),
        followers: usize,
        end: ClaimEnd,
    ) -> Result<(), BeforeEffect> {
        if !self.owns_claim(front, number) {
            return Err(BeforeEffect::FrontChanged);
        }
        let mut next = self.snapshot.clone();
        let taken = (1 + followers).min(next.items.len());
        let at = super::origin::now_ms();
        match end {
            ClaimEnd::BindingMismatch(origin) => next.owe(
                front.1.message_id,
                vec![origin],
                TerminalOutcome::Failed,
                at,
                Some(crate::services::imsg_reply::agy_input::MISMATCH),
            ),
            Terminal(outcome) => next.owe_queued(0..taken, outcome, at),
            ClaimEnd::HandOff | ClaimEnd::Transfer | ClaimEnd::Joined(_) => {
                if matches!(end, ClaimEnd::Transfer | ClaimEnd::Joined(true)) {
                    for bind in next.items[..taken]
                        .iter()
                        .flat_map(|item| &item.entry.binds)
                    {
                        next.admission_receipts.retain(|r| r != &bind.receipt);
                    }
                } else {
                    source_admission::settle_handed_off(&mut next, taken, at);
                }
                let members: Vec<_> = next.items[..taken].iter().map(sources::identity).collect();
                if !matches!(end, ClaimEnd::Transfer) {
                    next.deliver_setup_members(&members);
                }
                next.deliver_hold_notices(&members);
            }
        }
        next.items.drain(..taken);
        self.commit(next)?;
        self.revoke_front();
        Ok(())
    }

    pub fn clears_anything(&self) -> bool {
        self.snapshot.items.len() > attempted(self)
            || self.snapshot.retained_inputs.iter().any(clears_retained)
            || super::effort_continue::unqueued_continuation(&self.snapshot).is_some()
    }

    pub fn clear_waiting(&mut self) -> Result<ClearedWaiting, String> {
        let mut next = requeued(self, |_| true);
        let first = untried(self);
        let at = super::origin::now_ms();
        next.owe_queued(first..next.items.len(), TerminalOutcome::Cancelled, at);
        let queued: Vec<_> = next.items.drain(first..).collect();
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

fn clears_retained(entry: &RetainedInput) -> bool {
    !entry.native_held() && !entry.notice.is_cleared()
}

pub(super) fn owes_cancelled(entry: &RetainedInput) -> bool {
    !entry.notice.is_cleared()
        && matches!(entry.disposition, Some(RetainedDisposition::KnownNotSent))
        && entry.input.attempt.is_some()
        && !entry.notice.enqueued
        && !super::retained::permanently_refused(entry)
}
