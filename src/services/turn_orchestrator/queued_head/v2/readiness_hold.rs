//! A readiness hold gives the owner's unattempted front one fixed deadline; there the owner refuses
//! it without an attempt unless a reserve won first. Both are actor turns, so exactly one wins.
//! Under the staged pre-key hold policy the hold times its original's abnormal wait; at its
//! 10-minute cap the owner retains the original unsent with one notice instead.
use super::*;
use crate::db::turns::TerminalOutcome;
use crate::services::agents::origin_metadata::metadata_origin_id;
use serde_json::Value;

/// How long a held front waits for a ready read before the owner refuses it unsent.
const READINESS_HOLD_MS: u64 = 10_000;

/// How long an uncapped hold waits before the owner retains its original unsent.
const HOLD_DEADLINE_MS: u64 = 600_000;

/// Why a first reserve records its original's hold: the wait is counted from that grant.
pub(super) const FIRST_ATTEMPT: &str = "first_attempt";

/// Why a start waiting before any reserve keeps its hold: no read proved a live turn or readiness.
#[cfg(unix)]
const START_UNPROVEN: &str = "start_unproven";

/// Whether the staged pre-key hold policy governs `original`'s channel: its due retains, not refuses.
pub(super) fn uncapped(original: &PendingQueueItem) -> bool {
    use crate::services::claude_tui::owner_input::pre_key_hold_enabled;
    original.channel_id.is_some_and(pre_key_hold_enabled)
}

fn queued_binds<'a>(
    snapshot: &'a SnapshotV2,
    index: usize,
    member: &'a RefusedMember,
) -> impl Iterator<Item = &'a AdmissionBind> {
    snapshot.admission_binds.iter().filter(move |bind| {
        matches!(&bind.at, BindAt::Queued { index: at, item }
            if *at == index && *item == member.fingerprint)
    })
}

fn execution(bind: &AdmissionBind) -> Option<&Value> {
    bind.context.as_ref()?.execution.as_ref()
}

fn automatic_headless_start(context: &Value) -> bool {
    context["origin"] == "headless" && !ChannelMailboxHandle::person_input(Some(context))
}

impl SnapshotV2 {
    /// Records an owned routine's rejection for its run observer, or confirms that a known
    /// headless automation can use the failure receipt already owed by the removal.
    fn settle_automatic_readiness_refusal(
        &mut self,
        index: usize,
        original: &PendingQueueItem,
        reason: &str,
        now: u64,
    ) -> bool {
        let member = refused::refused_member(original);
        let start = {
            let mut binds = queued_binds(self, index, &member);
            binds
                .next()
                .filter(|_| binds.next().is_none())
                .and_then(|bind| execution(bind).map(|context| (bind, context)))
        };
        let Some((bind, context)) = start else {
            return false;
        };
        if context["origin"] == "routine"
            && let Some(run_id) = context["run_id"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
        {
            let origins = vec![run_id.to_owned()];
            let receipt = bind.receipt.clone();
            let rejection = (
                source_admission::digest(context),
                false,
                Some(reason.to_owned()),
            );
            self.remember_routine_withdrawal(receipt, rejection);
            self.owe(original.message_id, origins, TerminalOutcome::Failed, now);
            return true;
        }
        automatic_headless_start(context)
            && matches!(context["source"].as_str(), Some("routine" | "wake-watch"))
            && metadata_origin_id(context.get("metadata")).is_some()
    }
}

impl ReadinessHold {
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
    /// the stored one, so its due never moves.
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
            self.finish_boot_read(&front.1);
            return Ok(hold);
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
    /// An uncapped original has one clock: its identity hold starts where the older hold did.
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
        if let Some(hold) =
            held.filter(|hold| hold.identity_held_at_ms.is_some() || hold.cold_pane.is_some())
        {
            return Ok(hold.clone());
        }
        let mut next = self.snapshot.clone();
        let mut started = now;
        if let Some(old) = held {
            next.readiness_holds.retain(|saved| saved != old);
            if uncapped(&front.1) {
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

    /// Resolving identity lets any subsequent composer hold record its own deadline; an uncapped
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
        match uncapped(&front.1) || hold.cold_pane.is_some() {
            true => (next.readiness_holds.iter_mut())
                .filter(|saved| **saved == *hold)
                .for_each(|saved| saved.identity_held_at_ms = None),
            false => next.readiness_holds.retain(|saved| saved != hold),
        }
        self.commit(next)
    }

    /// Starts the wait clock of the uncapped front a drive granted: its stored hold's start, else
    /// the start an earlier grant of the same original opened, else `now`. Kept in memory only;
    /// the first reserve or start wait records it, and only an ended episode clears it.
    #[cfg(unix)]
    pub fn open_episode(&mut self, front: &Front, now: u64) {
        let member = refused::refused_member(&front.1);
        let held = self.snapshot.hold_for_member(&member);
        let open = (self.granted.as_ref()).filter(|(granted, _)| *granted == member);
        let started = (held.map(|hold| hold.started_at_ms))
            .or_else(|| open.map(|(_, started)| *started))
            .unwrap_or(now);
        self.granted = Some((member, started));
    }

    /// The start of the episode a grant opened for `original`, while it is still uncapped.
    pub(super) fn granted_start(&self, original: &PendingQueueItem) -> Option<u64> {
        let (member, started) = self.granted.as_ref()?;
        (uncapped(original) && *member == refused::refused_member(original)).then_some(*started)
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

    /// A pre-reserve refusal keeps the clock opened by its grant, if the episode is still active.
    #[cfg(unix)]
    pub fn keep_pre_reserve_episode(&mut self, front: &Front) -> Result<(), String> {
        if let Some(started) = self.granted_start(&front.1)
            && (self.claimed(front.1.message_id, front) || self.grant_number_of(front).is_some())
        {
            self.hold_readiness(front, FIRST_ATTEMPT, started)?;
        }
        Ok(())
    }

    /// Ends the front's episode behind a live turn: its hold and granted start go, so a later
    /// unproven wait starts a new clock.
    #[cfg(unix)]
    pub fn end_episode_for_turn(&mut self, front: &Front) -> Result<(), String> {
        if !self.front().is_some_and(|f| is_front(&f, front)) {
            return Err("not the owner's unattempted front".into());
        }
        let member = refused::refused_member(&front.1);
        let mut next = self.snapshot.clone();
        if next.end_episode(&member) {
            self.commit(next)?;
            self.finish_boot_read(&front.1);
        }
        if (self.granted.as_ref()).is_some_and(|(granted, _)| *granted == member) {
            self.granted = None;
        }
        Ok(())
    }

    /// The timed hold of an unattempted front, an identity hold included.
    pub fn front_hold(&self) -> Option<&ReadinessHold> {
        if self.snapshot.head_injection.is_some() {
            return None;
        }
        self.snapshot.readiness_hold(self.snapshot.items.first()?)
    }

    /// Remembers only episodes already overdue at boot. Repeat recovery preserves judgements
    /// already made by this owner.
    pub(super) fn remember_boot_holds(&mut self, now: u64) {
        self.unread_boot_holds.get_or_insert_with(|| {
            let staged = self.snapshot.uncapped();
            self.snapshot
                .readiness_holds
                .iter()
                .filter(|hold| staged && now >= hold.cap_at())
                .map(|hold| {
                    let member = RefusedMember {
                        identity: hold.identity.clone(),
                        fingerprint: hold.fingerprint.clone(),
                    };
                    (member, hold.started_at_ms)
                })
                .collect()
        });
    }

    fn awaits_boot_read(&self, hold: &ReadinessHold) -> bool {
        self.unread_boot_holds.as_ref().is_some_and(|holds| {
            holds.iter().any(|(member, started)| {
                *started == hold.started_at_ms
                    && member.identity == hold.identity
                    && member.fingerprint == hold.fingerprint
            })
        })
    }

    #[cfg(unix)]
    pub fn front_awaits_boot_read(&self) -> bool {
        self.front_hold()
            .is_some_and(|hold| self.awaits_boot_read(hold))
    }

    /// A different execution leaves the same original waiting on its existing cap.
    #[cfg(unix)]
    pub fn hold_cold_execution_mismatch(&mut self, front: &Front) -> Result<(), String> {
        self.hold_front(front)?;
        self.finish_boot_read(&front.1);
        Ok(())
    }

    pub(super) fn finish_boot_read(&mut self, original: &PendingQueueItem) {
        if let Some(holds) = self
            .unread_boot_holds
            .as_mut()
            .filter(|holds| !holds.is_empty())
        {
            let member = refused::refused_member(original);
            holds.retain(|(unread, _)| *unread != member);
        }
    }

    /// Refuses the expired front `expected` holds in one commit: its unit leaves, origins fail,
    /// and only sources, fingerprints and any owed notice stay. `Ok(false)` for a stale front.
    pub fn refuse_readiness_front(
        &mut self,
        expected: &ReadinessHold,
        now: u64,
    ) -> Result<bool, String> {
        if self.front_hold() != Some(expected) || !expected.expired(now) {
            return Ok(false);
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
            reason,
            notice: NoticeIntent {
                kind: refused::READINESS_UNPROVEN.into(),
                enqueued: notice_satisfied,
            },
            refused_at_ms: now,
        });
        self.commit(next)?;
        // The withdrawn grant or claim can no longer reserve, so a late writer sends no key.
        self.revoke_front();
        self.held = None;
        Ok(true)
    }

    /// The due of the front's hold under the current policy: an uncapped hold is capped from its
    /// start, so a hold recorded before the policy turned on keeps its start, not its due.
    pub(super) fn front_due(&self) -> Option<u64> {
        let hold = self.front_hold()?;
        if self.snapshot.items.first().is_some_and(uncapped) {
            return (!self.awaits_boot_read(hold)).then(|| hold.cap_at());
        }
        Some(hold.due_at_ms)
    }

    /// Ends the current front if its hold expired: refused, or retained at an uncapped hold's cap.
    /// `tick` and the boot recovery call it first; one policy read never mixes OFF's due into ON.
    pub(super) fn refuse_expired_front(&mut self, now: u64, boot: bool) -> Result<(), String> {
        let Some(hold) = self.front_hold().cloned() else {
            return Ok(());
        };
        match self.snapshot.items.first().is_some_and(uncapped) {
            // A clock gone back is a wait, not a cap: only `now` past start + cap ends it.
            true if boot || now < hold.cap_at() || self.awaits_boot_read(&hold) => Ok(()),
            true => self.retain_capped_front(&hold, now),
            false => self.refuse_readiness_front(&hold, now).map(drop),
        }
    }

    #[cfg(unix)]
    pub(super) fn retain_host_retry_front(
        &mut self,
        front: &Front,
        now: u64,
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
            cause: "host_retry_cap".into(),
            started_at_ms: now,
            due_at_ms: now,
            identity_held_at_ms: None,
            cold_pane: None,
            members: None,
        };
        self.retain_capped_front(&hold, now)
    }

    /// At the cap, retains the front's unit unsent and commits the origin receipts and notice intents.
    /// Withdrawing its grant or claim prevents a late writer from reserving and sending a key.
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
        next.owe_queued(0..unit.len(), TerminalOutcome::Failed, now);
        for (index, original) in unit.iter().enumerate() {
            let member = refused::refused_member(original);
            let automatic_start = queued_binds(&next, index, &member)
                .filter_map(execution)
                .any(automatic_headless_start);
            next.retained_inputs.push(RetainedInput {
                input: InputAttempt {
                    identity: member.identity,
                    original: original.clone(),
                    phase: HeadPhase::Reserved,
                    attempt: None,
                    payload: None,
                    confirmation_deadline_ms: None,
                    resolved_source: None,
                    payload_window: None,
                    routine_delivery: None,
                    resolved_target: None,
                    preparation_hold: None,
                    legacy_attempt: None,
                },
                reason: RetainedReason::Rejected {
                    reason: format!("readiness_cap: {}", expected.cause),
                    start_failure: None,
                },
                disposition: Some(RetainedDisposition::KnownNotSent),
                notice: NoticeIntent {
                    kind: "retained_retry_required".into(),
                    // The automatic start's failure receipt satisfies its reporting obligation.
                    enqueued: automatic_start,
                },
            });
        }
        for bind in &mut next.admission_binds {
            if let BindAt::Queued { index, .. } = &mut bind.at {
                if *index < unit.len() {
                    // The receipt still names the retained original and carries its execution context.
                    bind.at = BindAt::Opaque;
                } else {
                    *index -= unit.len();
                }
            }
        }
        next.items.drain(..unit.len());
        let dropped = super::effort_continue::Dropped::Only(&unit);
        super::effort_continue::close_dropped(&mut next, dropped);
        for item in &unit {
            next.handoff_input_left(&sources::identity(item));
        }
        next.readiness_holds.retain(|hold| {
            hold.identity != expected.identity || hold.fingerprint != expected.fingerprint
        });
        self.commit(next)?;
        self.revoke_front();
        self.granted = None;
        self.held = None;
        Ok(())
    }

    /// Whether the attempted head's original reached its readiness due; its first key then never
    /// starts and the leaf settles it through its own not-sent proof.
    pub(super) fn head_outlived_due(&self, now: u64) -> bool {
        let Some(head) = &self.snapshot.head_injection else {
            return false;
        };
        self.snapshot
            .readiness_hold(&head.original)
            .and_then(|hold| hold.first_key_due(&head.original))
            .is_some_and(|due| now >= due)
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
    pub(super) fn uncapped(&self) -> bool {
        let attempts =
            (self.head_injection.iter()).chain(self.retained_inputs.iter().map(|r| &r.input));
        let mut kept = (self.items.iter()).chain(attempts.map(|input| &input.original));
        kept.next().is_some_and(uncapped)
    }

    /// Drops the hold timing the original `member` names; an identity re-read keeps its own.
    pub(super) fn end_episode(&mut self, member: &RefusedMember) -> bool {
        // A cold retry carries execution authority until the queued original leaves this hold.
        if self
            .hold_for_member(member)
            .is_some_and(|hold| hold.cold_pane.is_some())
        {
            return false;
        }
        let before = self.readiness_holds.len();
        self.readiness_holds.retain(|hold| {
            hold.identity_held_at_ms.is_some()
                || hold.identity != member.identity
                || hold.fingerprint != member.fingerprint
        });
        let unpinned = self.end_notice_episode(member);
        self.readiness_holds.len() != before || unpinned
    }

    pub(super) fn end_notice_episode(&mut self, member: &RefusedMember) -> bool {
        // Its notice keeps its message, but a later episode times its stages from its own start;
        // a request still open keeps the pin until it settles.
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

    /// A retry keeps the first deadline and the first unit it covers.
    pub(super) fn remember_readiness_hold<'a>(
        &mut self,
        members: impl Iterator<Item = &'a PendingQueueItem>,
        cause: &str,
        now: u64,
    ) -> ReadinessHold {
        let mut members = members.peekable();
        let window = match members.peek().is_some_and(|front| uncapped(front)) {
            true => HOLD_DEADLINE_MS,
            false => READINESS_HOLD_MS,
        };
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
            due_at_ms: now.saturating_add(window),
            identity_held_at_ms: None,
            cold_pane: None,
        };
        self.readiness_holds.push(hold.clone());
        hold
    }

    /// Drops holds whose original the owner no longer queues, attempts or retains. An uncapped
    /// hold lives only while that exact original, body included, is queued or attempted.
    pub(super) fn prune_readiness_holds(&mut self) {
        if self.readiness_holds.is_empty() {
            return;
        }
        if self.uncapped() {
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
