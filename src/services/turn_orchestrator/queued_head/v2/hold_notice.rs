//! Delay notices of a person's pre-key held original: posted at 30 s, edited at 2 min. A claim
//! commits its retry time; only that request's own answer ends the stage.
use super::*;
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub struct ModalWait {
    pub since: u64,
    pub branch: &'static str,
    pub matched_line: &'static str,
}

/// When each stage falls due after the episode's start.
pub(crate) const HOLD_NOTICE_MS: [u64; 2] = [30_000, 120_000];
/// A cold session's first input after a restart posts no notice before this: a launch that
/// proves ready within it tells nothing.
pub(crate) const COLD_GRACE_MS: u64 = 60_000;
/// A claimed request's first retry: longer than the deduper's wait for a request in flight.
const CLAIM_RETRY_MS: u64 = 15_000;
const MODAL_NOTICE_MS: u64 = 60_000;
const RETRY_STEP_MS: u64 = 5_000;
const RETRY_CAP_MS: u64 = 60_000;

/// One claimed notice request; its nonce is fixed by the original, its episode and the stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoldNoticeRequest {
    pub(crate) member: RefusedMember,
    pub(crate) started_at_ms: u64,
    pub stage: u8,
    /// The message the first stage posted; a later stage edits it.
    pub edit: Option<u64>,
    /// The Discord message the notice replies to; `None` posts without a reference.
    pub reply_to: Option<u64>,
    pub cause: String,
    pub modal: Option<(&'static str, &'static str)>,
}

impl HoldNoticeRequest {
    pub fn delivered(&self, owner: &Owner) -> bool {
        owner.snapshot.delivered(&self.member.identity)
    }

    pub fn correlation_id(&self) -> String {
        let stable = serde_json::to_vec(&(&self.member.identity, &self.member.fingerprint))
            .unwrap_or_default();
        format!("prekey-hold:{:x}", Sha256::digest(stable))
    }

    pub fn semantic_id(&self) -> String {
        format!("{}:{}", self.started_at_ms, self.stage)
    }
}

/// When `stage` (0-based) falls due after the start; a cold session's first one waits the grace.
fn stage_at(stage: usize, grace: u64) -> Option<u64> {
    Some((*HOLD_NOTICE_MS.get(stage)?).max(grace))
}

/// The last stage whose time has come `elapsed` after the start.
fn owed(elapsed: u64, grace: u64) -> u8 {
    (0..HOLD_NOTICE_MS.len())
        .filter(|stage| stage_at(*stage, grace).is_some_and(|at| elapsed >= at))
        .count() as u8
}

/// The retry after the `tries`-th repeat of a claimed request.
fn backoff(tries: u8) -> u64 {
    let doubled = RETRY_STEP_MS.saturating_mul(1u64 << u32::from(tries.min(16)));
    doubled.min(RETRY_CAP_MS).max(CLAIM_RETRY_MS)
}

struct Target {
    member: RefusedMember,
    started: u64,
    cause: String,
    modal: Option<Arc<ModalWait>>,
    grace: u64,
    reply_to: Option<u64>,
}

impl Owner {
    pub(super) fn collect_delivered_notices(&mut self, next: &SnapshotV2) {
        for notice in &self.snapshot.hold_notices {
            if let Some(message) = notice.message_id
                && next.delivered(&notice.identity)
            {
                self.delivered_notices.push(message);
            }
        }
    }

    pub fn take_delivered_notices(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.delivered_notices)
    }

    pub fn watch_modal(&mut self, front: &Front, wait: &Arc<ModalWait>) {
        self.modal_notice = Some((refused::refused_member(&front.1), Arc::downgrade(wait)));
    }

    pub fn end_modal(&mut self, front: &Front) -> Result<(), String> {
        let member = refused::refused_member(&front.1);
        if matches!(&self.modal_notice, Some((watched, _)) if *watched == member) {
            let mut next = self.snapshot.clone();
            if next.end_notice_episode(&member) {
                self.commit(next)?;
            }
            self.modal_notice = None;
        }
        Ok(())
    }

    fn notice_original(&self) -> Option<&PendingQueueItem> {
        match &self.snapshot.head_injection {
            Some(head) => (head.phase == HeadPhase::Reserved).then_some(&head.original),
            None => self.snapshot.items.first(),
        }
    }

    /// The original whose episode the notices time: the attempted head's, else the queue front's,
    /// while the staged policy governs it and a person wrote it.
    fn notice_target(&self) -> Option<Target> {
        let snapshot = &self.snapshot;
        let original = self.notice_original()?;
        let contexts: Vec<_> = match &snapshot.head_injection {
            Some(head) => {
                let attempt = head.attempt.as_ref()?;
                let binds = snapshot.admission_binds.iter().filter(
                    |b| matches!(&b.at, BindAt::Attempt { attempt: a, .. } if a == attempt),
                );
                binds.map(execution).collect()
            }
            None => {
                let digest = snapshot.queued_digest(0)?;
                let binds = snapshot.admission_binds.iter().filter(
                    |b| matches!(&b.at, BindAt::Queued { index: 0, item } if *item == digest),
                );
                binds.map(execution).collect()
            }
        };
        let person = contexts.iter().copied();
        if !readiness_hold::uncapped(original)
            || !person.clone().all(ChannelMailboxHandle::person_input)
        {
            return None;
        }
        let hold = snapshot.readiness_hold(original);
        // A regrant that found no stored hold restarts the grant's clock, not the notice's.
        let member = refused::refused_member(original);
        let modal = self
            .modal_notice
            .as_ref()
            .filter(|(front, _)| *front == member)
            .and_then(|(_, wait)| wait.upgrade());
        let active = modal
            .as_ref()
            .map(|wait| wait.since)
            .or_else(|| hold.map(|hold| hold.started_at_ms))
            .or_else(|| self.granted_start(original))?;
        let started = snapshot
            .hold_notice(&member)
            .filter(|notice| modal.is_none() || notice.pending.is_some())
            .and_then(|notice| notice.started_at_ms)
            .unwrap_or(active);
        let (cause, grace) = if modal.is_some() {
            ("modal", MODAL_NOTICE_MS)
        } else {
            (
                hold.map_or(readiness_hold::FIRST_ATTEMPT, |hold| hold.cause.as_str()),
                if self.warm { 0 } else { COLD_GRACE_MS },
            )
        };
        let discord = person
            .flatten()
            .all(|c| c["origin"] != "imessage" && c["origin"] != "headless");
        Some(Target {
            member,
            started,
            cause: cause.into(),
            modal,
            grace,
            reply_to: discord.then_some(original.message_id),
        })
    }

    /// When the held original's next notice falls due: its open request's retry, else its next
    /// unclaimed stage (already past once a finished stage left a later one unclaimed).
    pub fn hold_notice_due(&self) -> Option<u64> {
        let target = self.notice_target()?;
        let notice = self.snapshot.hold_notice(&target.member);
        if let Some(notice) = notice.filter(|notice| notice.pending.is_some()) {
            return notice.next_try_ms;
        }
        let stage = notice.map_or(0, |notice| notice.stage);
        let at = stage_at(usize::from(stage), target.grace)?;
        Some(target.started.saturating_add(at))
    }

    /// Claims the notice request due at `now`, in one commit: a due retry of the open request, or
    /// the latest stage whose time came. `None` when nothing is due; a clock gone back skips.
    pub fn claim_hold_notice(&mut self, now: u64) -> Result<Option<HoldNoticeRequest>, String> {
        let Some(target) = self.notice_target() else {
            return Ok(None);
        };
        if now < target.started {
            return Ok(None);
        }
        let mut next = self.snapshot.clone();
        let at = (next.hold_notices.iter()).position(|n| n.names(&target.member));
        let mut notice = at.map_or_else(
            || HoldNotice::new(&target.member),
            |at| next.hold_notices[at].clone(),
        );
        notice.started_at_ms = Some(target.started);
        let stage = match notice.pending {
            Some(stage) if notice.next_try_ms.is_some_and(|at| at <= now) => {
                notice.tries = notice.tries.saturating_add(1);
                notice.next_try_ms = Some(now.saturating_add(backoff(notice.tries)));
                stage
            }
            Some(_) => return Ok(None),
            None => {
                let owed = owed(now - target.started, target.grace);
                if owed <= notice.stage {
                    return Ok(None);
                }
                notice.stage = owed;
                notice.pending = Some(owed);
                notice.tries = 0;
                notice.next_try_ms = Some(now.saturating_add(CLAIM_RETRY_MS));
                owed
            }
        };
        let request = HoldNoticeRequest {
            member: target.member,
            started_at_ms: target.started,
            stage,
            edit: notice.message_id,
            reply_to: target.reply_to,
            cause: target.cause,
            modal: target.modal.map(|wait| (wait.branch, wait.matched_line)),
        };
        match at {
            Some(at) => next.hold_notices[at] = notice,
            None => next.hold_notices.push(notice),
        }
        self.commit(next)?;
        Ok(Some(request))
    }

    /// Ends `request`'s stage with the message it posted; `false` when the original, its episode
    /// or its open stage moved on, so a late answer changes nothing.
    pub fn finish_hold_notice(
        &mut self,
        request: &HoldNoticeRequest,
        posted: Option<u64>,
    ) -> Result<bool, String> {
        if !self
            .notice_original()
            .is_some_and(|original| refused::refused_member(original) == request.member)
        {
            return Ok(false);
        }
        let mut next = self.snapshot.clone();
        let Some(notice) = (next.hold_notices.iter_mut()).find(|n| n.names(&request.member)) else {
            return Ok(false);
        };
        if notice.started_at_ms != Some(request.started_at_ms)
            || notice.pending != Some(request.stage)
        {
            return Ok(false);
        }
        notice.message_id = posted.or(notice.message_id);
        if std::mem::take(&mut notice.episode_ended) {
            notice.started_at_ms = None;
        }
        notice.pending = None;
        notice.next_try_ms = None;
        notice.tries = 0;
        self.commit(next)?;
        Ok(true)
    }
}

impl HoldNotice {
    fn new(member: &RefusedMember) -> Self {
        Self {
            identity: member.identity.clone(),
            fingerprint: member.fingerprint.clone(),
            started_at_ms: None,
            episode_ended: false,
            stage: 0,
            pending: None,
            next_try_ms: None,
            tries: 0,
            message_id: None,
        }
    }

    pub(super) fn names(&self, member: &RefusedMember) -> bool {
        self.identity == member.identity && self.fingerprint == member.fingerprint
    }
}

fn execution(bind: &AdmissionBind) -> Option<&serde_json::Value> {
    bind.context.as_ref().and_then(|c| c.execution.as_ref())
}

impl SnapshotV2 {
    fn delivered(&self, identity: &QueueIdentity) -> bool {
        self.terminal_identities
            .iter()
            .any(|entry| &entry.identity == identity)
    }

    fn hold_notice(&self, member: &RefusedMember) -> Option<&HoldNotice> {
        self.hold_notices.iter().find(|notice| notice.names(member))
    }

    /// Drops the notices of originals the owner no longer queues or attempts.
    pub(super) fn prune_hold_notices(&mut self) {
        if self.hold_notices.is_empty() {
            return;
        }
        let head = self.head_injection.iter().flat_map(InputAttempt::members);
        let live: Vec<RefusedMember> = (self.items.iter())
            .chain(head)
            .map(refused::refused_member)
            .collect();
        self.hold_notices
            .retain(|notice| live.iter().any(|member| notice.names(member)));
    }
}
