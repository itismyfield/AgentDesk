use super::*;
use crate::db::turns::TerminalOutcome;
use crate::services::agents::origin_metadata::metadata_origin_id;
use serde_json::Value;

const READINESS_HOLD_MS: u64 = 10_000;

const HOLD_DEADLINE_MS: u64 = 600_000;

pub(super) const FIRST_ATTEMPT: &str = "first_attempt";

const START_UNPROVEN: &str = "start_unproven";

pub(super) fn uncapped(original: &PendingQueueItem) -> bool {
    original.channel_id.is_some_and(uncapped_channel)
}

pub(super) fn uncapped_channel(channel: u64) -> bool {
    crate::services::claude_tui::owner_input::pre_key_hold_enabled(channel)
}

fn queued_executions<'a>(
    snapshot: &'a SnapshotV2,
    index: usize,
    member: &'a RefusedMember,
) -> impl Iterator<Item = (&'a AdmissionBind, Option<&'a Value>)> {
    let binds = snapshot.queued_binds(index).filter(
        move |bind| matches!(&bind.at, BindAt::Queued { item } if *item == member.fingerprint),
    );
    binds.map(|bind| {
        (
            bind,
            bind.context.as_ref().and_then(|c| c.execution.as_ref()),
        )
    })
}

fn automatic_headless_receipt(context: &Value) -> bool {
    context["origin"] == "headless"
        && !ChannelMailboxHandle::person_input(Some(context))
        && metadata_origin_id(context.get("metadata")).is_some()
}

impl SnapshotV2 {
    pub(super) fn automatic_queued(&self, index: usize, original: &PendingQueueItem) -> bool {
        let member = refused::refused_member(original);
        queued_executions(self, index, &member)
            .any(|(_, context)| context.is_some_and(automatic_headless_receipt))
    }

    fn settle_automatic_readiness_refusal(
        &mut self,
        index: usize,
        original: &PendingQueueItem,
        reason: &str,
        now: u64,
    ) -> bool {
        let member = refused::refused_member(original);
        let start = {
            let mut binds = queued_executions(self, index, &member);
            binds.next().filter(|_| binds.next().is_none())
        };
        let Some((bind, Some(context))) = start else {
            return false;
        };
        if context["origin"] == "routine"
            && let Some(run_id) = context["run_id"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
        {
            let origins = vec![run_id.to_owned()];
            let rejection = (
                source_admission::digest(context),
                false,
                Some(reason.to_owned()),
            );
            self.remember_routine_withdrawal(bind.receipt.clone(), rejection);
            self.owe(
                original.message_id,
                origins,
                TerminalOutcome::Failed,
                now,
                None,
            );
            return true;
        }
        automatic_headless_receipt(context)
    }
}

impl ReadinessHold {
    pub(crate) fn matches_item(&self, item: &PendingQueueItem) -> bool {
        self.identity == sources::identity(item)
            && self.fingerprint == source_admission::original_digest(item)
    }

    fn cap_at(&self) -> u64 {
        self.started_at_ms.saturating_add(HOLD_DEADLINE_MS)
    }

    fn first_key_due(&self, original: &PendingQueueItem) -> Option<u64> {
        if uncapped(original) {
            self.cold_pane.as_ref().map(|_| self.cap_at())
        } else {
            Some(self.due_at_ms)
        }
    }

    pub(super) fn matching_followers<'a>(
        &'a self,
        items: impl Iterator<Item = &'a PendingQueueItem>,
    ) -> impl Iterator<Item = &'a PendingQueueItem> {
        items
            .zip(self.members.iter().flatten().skip(1))
            .take_while(|(item, saved)| refused::refused_member(item) == **saved)
            .map(|(item, _)| item)
    }
}

impl Owner {
    pub fn hold_readiness(
        &mut self,
        front: &Front,
        cause: &str,
        now: u64,
    ) -> Result<ReadinessHold, String> {
        if !self.front().is_some_and(|f| is_front(&f, front)) {
            return Err("not the owner's unattempted front".into());
        }
        if let Some(hold) = self.snapshot.readiness_hold(&front.1).cloned() {
            Self::finish_boot_read(&mut self.unread_boot_holds, &front.1);
            return Ok(hold);
        }
        let mut next = self.snapshot.clone();
        let followers = self.followers();
        let members = std::iter::once(&front.1).chain(followers.iter());
        let hold = next.remember_readiness_hold(members, cause, now)?.clone();
        self.commit(next)?;
        Ok(hold)
    }

    pub fn hold_identity(
        &mut self,
        front: &Front,
        cause: &str,
        now: u64,
    ) -> Result<ReadinessHold, String> {
        self.hold_front(front)?;
        let member = refused::refused_member(&front.1);
        let held = self.snapshot.hold_for_member(&member);
        if let Some(hold) =
            held.filter(|hold| hold.identity_held_at_ms.is_some() || hold.cold_pane.is_some())
        {
            return Ok(hold.clone());
        }
        let mut next = self.snapshot.clone();
        let mut started = now;
        if let Some(old) = held {
            next.items[0].entry.readiness = None;
            if uncapped(&front.1) {
                started = old.started_at_ms;
            }
        }
        let followers = self.followers();
        let members = std::iter::once(&front.1).chain(followers.iter());
        let hold = next.remember_readiness_hold(members, cause, started)?;
        hold.identity_held_at_ms = Some(now);
        let hold = hold.clone();
        self.commit(next)?;
        Ok(hold)
    }

    pub fn finish_identity_hold(&mut self, front: &Front) -> Result<(), String> {
        let member = refused::refused_member(&front.1);
        let Some(hold) = self.snapshot.hold_for_member(&member) else {
            return Ok(());
        };
        if hold.identity_held_at_ms.is_none() {
            return Ok(());
        }
        if !self
            .front()
            .is_some_and(|current| is_front(&current, front))
        {
            return Err("not the owner's unattempted front".into());
        }
        let mut next = self.snapshot.clone();
        let slot = &mut next.items[0].entry.readiness;
        if uncapped(&front.1) || hold.cold_pane.is_some() {
            if let Some(saved) = slot {
                saved.identity_held_at_ms = None;
            }
        } else {
            *slot = None;
        }
        self.commit(next)
    }

    pub fn open_episode(&mut self, front: &Front, now: u64) {
        let member = refused::refused_member(&front.1);
        let held = self.snapshot.hold_for_member(&member);
        let open = (self.granted.as_ref()).filter(|(granted, _)| *granted == member);
        let started = (held.map(|hold| hold.started_at_ms))
            .or_else(|| open.map(|(_, started)| *started))
            .unwrap_or(now);
        self.granted = Some((member, started));
    }

    pub(super) fn granted_start(&self, original: &PendingQueueItem) -> Option<u64> {
        let (member, started) = self.granted.as_ref()?;
        (uncapped(original) && *member == refused::refused_member(original)).then_some(*started)
    }

    pub(super) fn time_first_attempt(
        &self,
        next: &mut SnapshotV2,
        original: &PendingQueueItem,
        followers: &[PendingQueueItem],
    ) -> Result<(), String> {
        if let Some(started) = self.granted_start(original) {
            let unit = std::iter::once(original).chain(followers.iter());
            next.remember_readiness_hold(unit, FIRST_ATTEMPT, started)?;
        }
        Ok(())
    }

    pub fn keep_pre_reserve_episode(&mut self, front: &Front) -> Result<(), String> {
        self.keep_granted_episode(front, FIRST_ATTEMPT)
    }

    pub fn hold_refused_start(&mut self, front: &Front) -> Result<(), String> {
        if self.front_hold().is_none() {
            self.keep_granted_episode(front, START_UNPROVEN)?;
        }
        self.hold_front(front)
    }

    fn keep_granted_episode(&mut self, front: &Front, cause: &str) -> Result<(), String> {
        if let Some(started) = self.granted_start(&front.1)
            && (self.claimed(front.1.message_id, front) || self.grant_number_of(front).is_some())
        {
            self.hold_readiness(front, cause, started)?;
        }
        Ok(())
    }

    pub fn end_episode_for_turn(&mut self, front: &Front) -> Result<(), String> {
        if !self.front().is_some_and(|f| is_front(&f, front)) {
            return Err("not the owner's unattempted front".into());
        }
        let member = refused::refused_member(&front.1);
        let mut next = self.snapshot.clone();
        if next.end_episode(&member) {
            self.commit(next)?;
            Self::finish_boot_read(&mut self.unread_boot_holds, &front.1);
        }
        if (self.granted.as_ref()).is_some_and(|(granted, _)| *granted == member) {
            self.granted = None;
        }
        Ok(())
    }

    pub fn front_hold(&self) -> Option<&ReadinessHold> {
        if self.snapshot.head_injection.is_some() {
            return None;
        }
        self.snapshot.readiness_hold(self.snapshot.items.first()?)
    }

    pub(super) fn remember_boot_holds(&mut self, now: u64) {
        let boot_ends = now.saturating_add(HOLD_DEADLINE_MS);
        self.unread_boot_holds.get_or_insert_with(|| {
            self.snapshot
                .items
                .iter()
                .filter_map(|item| {
                    item.entry
                        .readiness
                        .as_deref()
                        .filter(|hold| now >= hold.cap_at() && uncapped(item))
                })
                .map(|hold| {
                    let member = RefusedMember {
                        identity: hold.identity.clone(),
                        fingerprint: hold.fingerprint.clone(),
                    };
                    (member, boot_ends)
                })
                .collect()
        });
    }

    fn cap_due(&self, hold: &ReadinessHold) -> u64 {
        let unread = self.unread_boot_holds.iter().flatten().find(|(member, _)| {
            member.identity == hold.identity && member.fingerprint == hold.fingerprint
        });
        unread
            .map_or(0, |(_, boot_ends)| *boot_ends)
            .max(hold.cap_at())
    }

    pub(super) fn finish_boot_read(
        unread: &mut Option<Vec<(RefusedMember, u64)>>,
        original: &PendingQueueItem,
    ) {
        if let Some(holds) = unread.as_mut().filter(|holds| !holds.is_empty()) {
            let member = refused::refused_member(original);
            holds.retain(|(unread, _)| *unread != member);
        }
    }

    pub fn settle_choice_wait(&mut self, now: u64, abandoned: bool) -> Result<bool, String> {
        let Some(item) = self.snapshot.items.first() else {
            return Ok(false);
        };
        let Some(hold) = self.snapshot.readiness_hold(item).cloned() else {
            return Ok(false);
        };
        if !uncapped(item)
            || !self.person_at(0)
            || hold.cold_pane.is_some()
            || hold.started_at_ms > now
            || abandoned && self.snapshot.head_injection.is_some()
        {
            return Ok(false);
        }
        if abandoned {
            self.retain_capped_front(&hold, now)?;
        } else {
            let mut next = self.snapshot.clone();
            next.items[0].entry.readiness = Some(Box::new(ReadinessHold {
                started_at_ms: now,
                due_at_ms: now.saturating_add(HOLD_DEADLINE_MS),
                ..hold
            }));
            self.commit(next)?;
        }
        Ok(true)
    }

    pub(super) fn settle_expired_front(&mut self, now: u64) -> Result<(), String> {
        use crate::services::claude_tui::input::PreparationHold;
        let Some(expected) = self.front_hold().cloned() else {
            return Ok(());
        };
        let staged = self.snapshot.items.first().is_some_and(uncapped);
        let expired = if staged {
            now >= self.cap_due(&expected)
        } else {
            expected.expired(now)
        };
        if !expired {
            return Ok(());
        }
        if staged || expected.cause == PreparationHold::COLD_PANE_UNOBSERVED {
            return self.retain_capped_front(&expected, now);
        }
        let unit: Vec<PendingQueueItem> = std::iter::once(&self.snapshot.items[0])
            .chain(expected.matching_followers(self.snapshot.items.iter().skip(1)))
            .cloned()
            .collect();
        let mut next = self.snapshot.clone();
        next.owe_queued(0..unit.len(), TerminalOutcome::Failed, now);
        let reason = format!("readiness_deadline: {}", expected.cause);
        let mut notice_satisfied = true;
        for (index, original) in unit.iter().enumerate() {
            notice_satisfied &=
                next.settle_automatic_readiness_refusal(index, original, &reason, now);
        }
        next.items.drain(..unit.len());
        next.cancel_refused_continuation(&unit);
        next.closed.refuse(RefusedInput {
            input: RefusalKey {
                attempt: None,
                identity: expected.identity.clone(),
            },
            members: unit.iter().map(refused::refused_member).collect(),
            reason,
            notice: NoticeIntent {
                kind: refused::READINESS_UNPROVEN.into(),
                enqueued: notice_satisfied,
            },
            refused_at_ms: now,
        });
        self.commit(next)?;
        self.revoke_front();
        self.held = None;
        Ok(())
    }

    pub fn front_due(&self) -> Option<u64> {
        let hold = self.front_hold()?;
        if self.snapshot.items.first().is_some_and(uncapped) {
            return Some(self.cap_due(hold));
        }
        Some(hold.due_at_ms)
    }

    pub(super) fn retain_host_front(
        &mut self,
        front: &Front,
        now: u64,
        cause: &str,
    ) -> Result<(), String> {
        if !self
            .front()
            .is_some_and(|current| is_front(&current, front))
        {
            return Err("host retry cap lost its unattempted front".into());
        }
        let member = refused::refused_member(&front.1);
        let hold = ReadinessHold {
            identity: member.identity,
            fingerprint: member.fingerprint,
            cause: cause.into(),
            started_at_ms: now,
            due_at_ms: now,
            identity_held_at_ms: None,
            cold_pane: None,
            members: None,
        };
        self.retain_capped_front(&hold, now)
    }

    pub(super) fn retain_capped_front(
        &mut self,
        expected: &ReadinessHold,
        now: u64,
    ) -> Result<(), String> {
        let unit: Vec<PendingQueueItem> = std::iter::once(&self.snapshot.items[0])
            .chain(expected.matching_followers(self.snapshot.items.iter().skip(1)))
            .cloned()
            .collect();
        let mut next = self.snapshot.clone();
        let reason = format!("readiness_cap: {}", expected.cause);
        next.owe_queued_with_reason(0..unit.len(), TerminalOutcome::Failed, now, Some(&reason));
        for (index, original) in unit.iter().enumerate() {
            let receipt_owed = next.automatic_queued(index, original);
            next.retained_inputs.push(RetainedInput::unattempted(
                original,
                reason.clone(),
                None,
                receipt_owed,
            ));
        }
        next.retain_unattempted(unit.len());
        let dropped = super::effort_continue::Dropped::Only(&unit);
        super::effort_continue::close_dropped(&mut next, dropped);
        self.commit(next)?;
        self.revoke_front();
        self.granted = None;
        self.held = None;
        Ok(())
    }

    pub(super) fn head_outlived_due(&self, now: u64) -> bool {
        let Some(head) = &self.snapshot.head_injection else {
            return false;
        };
        self.snapshot
            .readiness_hold(&head.original)
            .and_then(|hold| hold.first_key_due(&head.original))
            .is_some_and(|due| now >= due)
    }

    pub fn attempt_readiness_hold(&self, key: &AttemptRef) -> Option<&ReadinessHold> {
        let head = self
            .snapshot
            .head_injection
            .as_ref()
            .filter(|head| key.matches(head))?;
        self.snapshot.readiness_hold(&head.original)
    }

    pub fn approve_native_first_key(
        &mut self,
        key: &AttemptRef,
        now: &dyn Fn() -> u64,
    ) -> Result<(), String> {
        if self.pending.is_some()
            || !self.snapshot.head_injection.as_ref().is_some_and(|head| {
                key.matches(head)
                    && head.phase == HeadPhase::MayHaveSent
                    && head
                        .payload
                        .as_ref()
                        .is_some_and(|payload| payload.attribution.get("native_intent").is_some())
            })
        {
            return Err("native first key reservation changed".into());
        }
        self.approve_first_key(key, now)
    }

    pub fn approve_first_key(
        &mut self,
        key: &AttemptRef,
        now: &dyn Fn() -> u64,
    ) -> Result<(), String> {
        if self.first_key_approved.as_ref() == Some(key) {
            return Ok(());
        }
        let hold = self.attempt_readiness_hold(key);
        let has_hold = hold.is_some();
        let readiness_due = hold.and_then(|hold| {
            let head = self.snapshot.head_injection.as_ref()?;
            hold.first_key_due(&head.original)
        });
        if readiness_due.is_some_and(|due| now() >= due) {
            self.due_refused = Some(key.clone());
            return Err("readiness_deadline".into());
        }
        self.approve_routine_first_key(key, now)?;
        if has_hold {
            self.first_key_approved = Some(key.clone());
        }
        Ok(())
    }

    pub fn leaf_outlived_due(&mut self, key: &AttemptRef, now: &dyn Fn() -> u64) -> bool {
        let refused = self.due_refused.take_if(|refused| refused == key).is_some();
        refused
            || self
                .attempt_readiness_hold(key)
                .is_some_and(|hold| now() >= hold.due_at_ms)
    }
}

impl SnapshotV2 {
    pub(super) fn readiness_hold(&self, original: &PendingQueueItem) -> Option<&ReadinessHold> {
        self.hold_for_member(&refused::refused_member(original))
    }

    fn hold_for_member(&self, member: &RefusedMember) -> Option<&ReadinessHold> {
        self.items
            .iter()
            .filter_map(|item| item.entry.readiness.as_deref())
            .find(|hold| hold.identity == member.identity && hold.fingerprint == member.fingerprint)
    }

    pub(super) fn end_episode(&mut self, member: &RefusedMember) -> bool {
        let slot = self
            .items
            .iter_mut()
            .map(|item| &mut item.entry.readiness)
            .find(|slot| {
                slot.as_ref().is_some_and(|hold| {
                    hold.identity == member.identity && hold.fingerprint == member.fingerprint
                })
            });
        if let Some(slot) = slot {
            if slot.as_ref().is_some_and(|hold| hold.cold_pane.is_some()) {
                return false;
            }
            if slot
                .take_if(|hold| hold.identity_held_at_ms.is_none())
                .is_some()
            {
                self.end_notice_episode(member);
                return true;
            }
        }
        self.end_notice_episode(member)
    }

    pub(super) fn end_notice_episode(&mut self, member: &RefusedMember) -> bool {
        let mut unpinned = false;
        for notice in (self.hold_notices.iter_mut()).filter(|notice| notice.names(member)) {
            if notice.started_at_ms.is_none() || notice.episode_ended {
                continue;
            }
            unpinned = true;
            match notice.pending {
                Some(_) => notice.episode_ended = true,
                None => notice.started_at_ms = None,
            }
        }
        unpinned
    }

    pub(super) fn remember_readiness_hold<'a>(
        &mut self,
        members: impl Iterator<Item = &'a PendingQueueItem>,
        cause: &str,
        now: u64,
    ) -> Result<&mut ReadinessHold, String> {
        let mut members = members.map(refused::refused_member);
        let original = members.next().ok_or("empty readiness unit")?;
        let item = self
            .items
            .first_mut()
            .filter(|item| refused::refused_member(item) == original)
            .ok_or("readiness hold lost its front")?;
        let window = match uncapped(item) {
            true => HOLD_DEADLINE_MS,
            false => READINESS_HOLD_MS,
        };
        Ok(item
            .entry
            .readiness
            .get_or_insert_with(|| {
                Box::new(ReadinessHold {
                    identity: original.identity.clone(),
                    fingerprint: original.fingerprint.clone(),
                    members: Some(std::iter::once(original).chain(members).collect()),
                    cause: cause.into(),
                    started_at_ms: now,
                    due_at_ms: now.saturating_add(window),
                    identity_held_at_ms: None,
                    cold_pane: None,
                })
            })
            .as_mut())
    }
}

#[cfg(all(test, unix))]
#[path = "readiness_hold_tests.rs"]
mod tests;
