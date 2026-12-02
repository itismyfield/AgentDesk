//! A readiness hold times the owner's unattempted front from a fixed start. At its due the owner
//! refuses it without an attempt unless a reserve won first. Both are actor turns, so exactly one wins.
//! Under the staged pre-key hold policy the hold times only its original's abnormal wait; at its
//! 10-minute cap the owner retains the original unsent with one notice instead.
use super::*;
use crate::db::turns::TerminalOutcome;

/// How long a held front waits for a ready read before the owner refuses it unsent.
const READINESS_HOLD_MS: u64 = 10_000;

/// How long a staged hold waits before its original leaves the front retained.
const HOLD_DEADLINE_MS: u64 = 600_000;

fn readiness_due(started_at_ms: u64, staged: bool) -> u64 {
    let window = if staged {
        HOLD_DEADLINE_MS
    } else {
        READINESS_HOLD_MS
    };
    started_at_ms.saturating_add(window)
}

/// The reason prefix of an original a staged hold retained at its cap; its notice names the wait.
pub const HOLD_CAP: &str = "readiness_cap";

/// Why a first reserve records its original's hold: the wait is counted from that grant.
pub(super) const FIRST_ATTEMPT: &str = "first_attempt";

/// Why a start waiting before any reserve keeps its hold: no read proved a live turn or readiness.
#[cfg(unix)]
const START_UNPROVEN: &str = "start_unproven";

/// Whether the staged pre-key hold policy governs `original`'s channel: its due retains, not refuses.
pub(super) fn staged(original: &PendingQueueItem) -> bool {
    use crate::services::claude_tui::owner_input::pre_key_hold_enabled;
    original.channel_id.is_some_and(pre_key_hold_enabled)
}

impl ReadinessHold {
    /// Matches only the surviving prefix of the first held unit, excluding its front.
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
    /// Records the first hold of the unattempted `front`; a later hold of the same original returns
    /// the stored one, so its start never moves.
    pub fn hold_readiness(
        &mut self,
        front: &Front,
        cause: &str,
        now: u64,
    ) -> Result<ReadinessHold, String> {
        if !self.front().is_some_and(|f| is_front(&f, front)) {
            return Err("not the owner's unattempted front".into());
        }
        if let Some(hold) = self
            .snapshot
            .hold_for_member(&refused::refused_member(&front.1))
        {
            return Ok(hold.clone());
        }
        let mut next = self.snapshot.clone();
        let followers = self.followers();
        let members = std::iter::once(&front.1).chain(followers.iter());
        let hold = next.remember_readiness_hold(members, cause, now);
        self.commit(next)?;
        Ok(hold)
    }

    /// Holds the original for an identity re-read under a readiness due counted from its first
    /// identity hold: it replaces an older readiness due, and a later identity hold keeps it.
    /// A staged original has one clock: its identity hold starts where the older hold did.
    #[cfg(unix)]
    pub fn hold_identity(
        &mut self,
        front: &Front,
        cause: &str,
        now: u64,
    ) -> Result<ReadinessHold, String> {
        self.hold_front(front)?;
        let member = refused::refused_member(&front.1);
        let held = self.snapshot.hold_for_member(&member);
        if let Some(hold) = held.filter(|hold| hold.identity_held_at_ms.is_some()) {
            return Ok(hold.clone());
        }
        let mut next = self.snapshot.clone();
        let mut started = now;
        if let Some(old) = held {
            next.readiness_holds.retain(|saved| saved != old);
            if staged(&front.1) {
                started = old.started_at_ms;
            }
        }
        let followers = self.followers();
        let members = std::iter::once(&front.1).chain(followers.iter());
        next.remember_readiness_hold(members, cause, started);
        let hold = next
            .readiness_holds
            .last_mut()
            .ok_or("identity hold not recorded")?;
        hold.identity_held_at_ms = Some(now);
        let hold = hold.clone();
        self.commit(next)?;
        Ok(hold)
    }

    /// Resolving identity lets any subsequent composer hold record its own deadline; a staged
    /// hold stays to time its original and only stops waiting on the identity.
    #[cfg(unix)]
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
        match staged(&front.1) {
            true => (next.readiness_holds.iter_mut())
                .filter(|saved| **saved == *hold)
                .for_each(|saved| saved.identity_held_at_ms = None),
            false => next.readiness_holds.retain(|saved| saved != hold),
        }
        self.commit(next)
    }

    /// Starts the wait clock of the staged front a drive granted: its stored hold's start, else
    /// `now`. Kept in memory only; the first reserve or start wait records it.
    #[cfg(unix)]
    pub fn open_episode(&mut self, front: &Front, now: u64) {
        let member = refused::refused_member(&front.1);
        let held = self.snapshot.hold_for_member(&member);
        let started = held.map_or(now, |hold| hold.started_at_ms);
        self.granted = Some((member, started));
    }

    /// The start of the episode a grant opened for `original`, while it is still staged.
    pub(super) fn granted_start(&self, original: &PendingQueueItem) -> Option<u64> {
        let (member, started) = self.granted.as_ref()?;
        (staged(original) && *member == refused::refused_member(original)).then_some(*started)
    }

    /// A first reserve records the hold of the original its grant started timing, in `next`.
    pub(super) fn time_first_attempt(
        &self,
        next: &mut SnapshotV2,
        original: &PendingQueueItem,
        followers: &[PendingQueueItem],
    ) {
        if let Some(started) = self.granted_start(original) {
            let unit = std::iter::once(original).chain(followers.iter());
            next.remember_readiness_hold(unit, FIRST_ATTEMPT, started);
        }
    }

    /// Keeps the front's wait clock through a start wait no live turn explains: a first wait
    /// records the hold from its grant's start, a later one returns the stored hold.
    #[cfg(unix)]
    pub fn keep_episode(&mut self, front: &Front, now: u64) -> Result<(), String> {
        let started = self.granted_start(&front.1).unwrap_or(now);
        self.hold_readiness(front, START_UNPROVEN, started)
            .map(drop)
    }

    /// Ends the front's episode behind a live turn: its hold and granted start go, so a later
    /// unproven wait starts a new clock.
    #[cfg(unix)]
    pub fn end_episode_for_turn(&mut self, front: &Front) -> Result<(), String> {
        if !self.front().is_some_and(|f| is_front(&f, front)) {
            return Err("not the owner's unattempted front".into());
        }
        let member = refused::refused_member(&front.1);
        if (self.granted.as_ref()).is_some_and(|(granted, _)| *granted == member) {
            self.granted = None;
        }
        let mut next = self.snapshot.clone();
        match next.end_episode(&member) {
            true => self.commit(next),
            false => Ok(()),
        }
    }

    /// The timed hold of an unattempted front, an identity hold included.
    pub fn front_hold(&self) -> Option<&ReadinessHold> {
        if self.snapshot.head_injection.is_some() {
            return None;
        }
        self.snapshot.readiness_hold(self.snapshot.items.first()?)
    }

    /// Interprets the stored start under the current policy, including after a reload.
    pub(super) fn front_hold_timing(&self) -> Option<(&ReadinessHold, bool, u64)> {
        let hold = self.front_hold()?;
        let staged = self.snapshot.items.first().is_some_and(staged);
        Some((hold, staged, readiness_due(hold.started_at_ms, staged)))
    }

    /// Refuses the expired front `expected` holds in one commit: its unit leaves, origins fail,
    /// and only sources, fingerprints and one notice stay. `Ok(false)` when no longer that front.
    pub fn refuse_readiness_front(
        &mut self,
        expected: &ReadinessHold,
        now: u64,
    ) -> Result<bool, String> {
        let Some((hold, false, due)) = self.front_hold_timing() else {
            return Ok(false);
        };
        if hold != expected || !hold.expired(now, due) {
            return Ok(false);
        }
        self.refuse_held_front(expected, now)?;
        Ok(true)
    }

    fn refuse_held_front(&mut self, expected: &ReadinessHold, now: u64) -> Result<(), String> {
        let unit: Vec<PendingQueueItem> = std::iter::once(&self.snapshot.items[0])
            .chain(expected.matching_followers(self.snapshot.items.iter().skip(1)))
            .cloned()
            .collect();
        let mut next = self.snapshot.clone();
        next.owe_queued(0..unit.len(), TerminalOutcome::Failed, now);
        for item in &unit {
            next.items.remove(0);
            next.unbind_item(0);
            next.handoff_input_left(&sources::identity(item));
        }
        next.cancel_refused_continuation(&unit);
        next.readiness_holds.retain(|hold| hold != expected);
        next.refused_fronts.push(RefusedFront {
            input: FrontRef {
                identity: expected.identity.clone(),
            },
            members: unit.iter().map(refused::refused_member).collect(),
            reason: format!("readiness_deadline: {}", expected.cause),
            notice: NoticeIntent {
                kind: refused::READINESS_UNPROVEN.into(),
                enqueued: false,
            },
            refused_at_ms: now,
        });
        self.commit(next)?;
        // The withdrawn grant or claim can no longer reserve, so a late writer sends no key.
        self.revoke_front();
        self.held = None;
        Ok(())
    }

    /// Retains the staged front `expected` holds at its cap in one commit: its unit leaves unsent
    /// with its bodies kept, and the withdrawn grant or claim can no longer reserve a key.
    fn retain_capped_front(&mut self, expected: &ReadinessHold, now: u64) -> Result<(), String> {
        let unit: Vec<PendingQueueItem> = std::iter::once(&self.snapshot.items[0])
            .chain(expected.matching_followers(self.snapshot.items.iter().skip(1)))
            .cloned()
            .collect();
        let mut next = self.snapshot.clone();
        let reason = format!("{HOLD_CAP}: {}", expected.cause);
        next.retain_unattempted(&unit, now, |_| RetainedReason::Rejected {
            reason: reason.clone(),
            start_failure: None,
        });
        for item in &unit {
            next.handoff_input_left(&sources::identity(item));
        }
        next.readiness_holds.retain(|hold| hold != expected);
        self.commit(next)?;
        self.revoke_front();
        self.granted = None;
        self.held = None;
        Ok(())
    }

    /// Ends the current front if its hold expired: refused, or retained under the staged policy.
    /// `tick` and the boot recovery call it before any drive looks at the front.
    pub(super) fn refuse_expired_front(&mut self, now: u64) -> Result<(), String> {
        let Some((hold, staged, due)) = self.front_hold_timing() else {
            return Ok(());
        };
        if !hold.expired(now, due) {
            return Ok(());
        }
        let hold = hold.clone();
        match staged {
            true => self.retain_capped_front(&hold, now),
            false => self.refuse_held_front(&hold, now),
        }
    }

    /// Whether the attempted head's original reached its readiness due; its first key then never
    /// starts and the leaf settles it through its own not-sent proof.
    pub(super) fn head_outlived_due(&self, now: u64) -> bool {
        let Some(head) = &self.snapshot.head_injection else {
            return false;
        };
        self.snapshot
            .readiness_hold(&head.original)
            .is_some_and(|hold| !staged(&head.original) && now >= hold.due_at_ms)
    }

    /// The readiness due of `key`'s original while `key` is the attempted head.
    pub fn attempt_readiness_hold(&self, key: &AttemptRef) -> Option<&ReadinessHold> {
        let head = self
            .snapshot
            .head_injection
            .as_ref()
            .filter(|head| key.matches(head))?;
        self.snapshot.readiness_hold(&head.original)
    }

    /// Approves `key`'s first key (C-s included) before its readiness and routine delivery deadlines.
    /// The clock is read only when the original has an applicable deadline.
    pub fn approve_first_key(
        &mut self,
        key: &AttemptRef,
        now: &dyn Fn() -> u64,
    ) -> Result<(), String> {
        if self.first_key_approved.as_ref() == Some(key) {
            return Ok(());
        }
        let readiness_due = self.attempt_readiness_hold(key).map(|hold| hold.due_at_ms);
        let head = self.snapshot.head_injection.as_ref();
        let unstaged = || !head.is_some_and(|head| staged(&head.original));
        if readiness_due.is_some_and(|due| unstaged() && now() >= due) {
            self.due_refused = Some(key.clone());
            return Err("readiness_deadline".into());
        }
        self.approve_routine_first_key(key, now)?;
        if readiness_due.is_some() {
            self.first_key_approved = Some(key.clone());
        }
        Ok(())
    }

    /// Whether `key`'s leaf, ended with no key, outlived its original's due: refused at its first
    /// key, or past the due when it gave up without reaching one.
    pub fn leaf_outlived_due(&mut self, key: &AttemptRef, now: &dyn Fn() -> u64) -> bool {
        let refused = self.due_refused.take_if(|refused| refused == key).is_some();
        refused
            || self
                .attempt_readiness_hold(key)
                .is_some_and(|hold| now() >= hold.due_at_ms)
    }

    /// Marks an attemptless front refusal's notice sent; `None` when none names `identity`.
    pub(super) fn front_refusal_told(
        &mut self,
        identity: &QueueIdentity,
    ) -> Option<Result<(), String>> {
        let mut next = self.snapshot.clone();
        let entry = (next.refused_fronts.iter_mut()).find(|r| r.input.identity == *identity)?;
        if entry.notice.enqueued {
            return Some(Ok(()));
        }
        entry.notice.enqueued = true;
        Some(self.commit(next))
    }
}

impl SnapshotV2 {
    pub(super) fn readiness_hold(&self, original: &PendingQueueItem) -> Option<&ReadinessHold> {
        self.hold_for_member(&refused::refused_member(original))
    }

    fn hold_for_member(&self, member: &RefusedMember) -> Option<&ReadinessHold> {
        self.readiness_holds
            .iter()
            .find(|hold| hold.identity == member.identity && hold.fingerprint == member.fingerprint)
    }

    /// Whether the staged pre-key hold policy governs the channel whose inputs this snapshot keeps.
    pub(super) fn staged(&self) -> bool {
        let attempts =
            (self.head_injection.iter()).chain(self.retained_inputs.iter().map(|r| &r.input));
        let mut kept = (self.items.iter()).chain(attempts.map(|input| &input.original));
        kept.next().is_some_and(staged)
    }

    /// Drops the hold timing the original `member` names; an identity re-read keeps its own.
    pub(super) fn end_episode(&mut self, member: &RefusedMember) -> bool {
        let before = self.readiness_holds.len();
        self.readiness_holds.retain(|hold| {
            hold.identity_held_at_ms.is_some()
                || hold.identity != member.identity
                || hold.fingerprint != member.fingerprint
        });
        self.readiness_holds.len() != before
    }

    /// A retry keeps the first deadline and the first unit it covers.
    pub(super) fn remember_readiness_hold<'a>(
        &mut self,
        members: impl Iterator<Item = &'a PendingQueueItem>,
        cause: &str,
        now: u64,
    ) -> ReadinessHold {
        let mut members = members.peekable();
        let due_at_ms = readiness_due(now, members.peek().is_some_and(|front| staged(front)));
        let mut members = members.map(refused::refused_member);
        let original = members.next().expect("held unit has a front");
        if let Some(hold) = self.hold_for_member(&original) {
            return hold.clone();
        }
        let hold = ReadinessHold {
            identity: original.identity.clone(),
            fingerprint: original.fingerprint.clone(),
            members: Some(std::iter::once(original).chain(members).collect()),
            cause: cause.into(),
            started_at_ms: now,
            due_at_ms,
            identity_held_at_ms: None,
        };
        self.readiness_holds.push(hold.clone());
        hold
    }

    /// Drops holds whose original the owner no longer queues, attempts or retains. A staged hold
    /// lives only while that exact original, body included, is queued or attempted.
    pub(super) fn prune_readiness_holds(&mut self) {
        if self.readiness_holds.is_empty() {
            return;
        }
        if self.staged() {
            let head = self.head_injection.iter();
            let live: Vec<RefusedMember> = (self.items.iter())
                .chain(head.flat_map(InputAttempt::members))
                .map(refused::refused_member)
                .collect();
            let lives = |hold: &ReadinessHold| {
                let same = |m: &RefusedMember| {
                    m.identity == hold.identity && m.fingerprint == hold.fingerprint
                };
                live.iter().any(same)
            };
            self.readiness_holds.retain(lives);
            return;
        }
        let attempts =
            (self.head_injection.iter()).chain(self.retained_inputs.iter().map(|r| &r.input));
        let live: Vec<QueueIdentity> = (self.items.iter())
            .chain(attempts.flat_map(InputAttempt::members))
            .map(sources::identity)
            .collect();
        self.readiness_holds
            .retain(|hold| live.contains(&hold.identity));
    }
}

#[cfg(all(test, unix))]
#[path = "readiness_hold_tests.rs"]
mod tests;
