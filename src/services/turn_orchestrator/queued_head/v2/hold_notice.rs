//! Delay notices of a person's pre-key held original: posted at 30 s, edited at 2 min. A claim
//! commits its retry time; only that request's own answer ends the stage.
use super::*;
use adk_failure_policy::{Disposition, Failure, RetryBudget, resolve};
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
const DELIVERED_STAGE: u8 = HOLD_NOTICE_MS.len() as u8 + 1;
const DELIVERED_TRY_CAP: u32 = 12;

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
    pub delivered: bool,
}

impl HoldNoticeRequest {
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

    pub fn hold_notice_due(&self) -> Option<u64> {
        let delivered = self.snapshot.hold_notices.iter();
        delivered
            .filter_map(HoldNotice::delivered_due)
            .chain(self.front_notice_due())
            .min()
    }

    /// When the held original's next notice falls due: its open request's retry, else its next
    /// unclaimed stage (already past once a finished stage left a later one unclaimed).
    fn front_notice_due(&self) -> Option<u64> {
        let target = self.notice_target()?;
        let notice = self.snapshot.hold_notice(&target.member);
        if let Some(notice) = notice.filter(|notice| notice.pending.is_some()) {
            return notice.next_try_ms;
        }
        let stage = notice.map_or(0, |notice| notice.stage);
        let at = stage_at(usize::from(stage), target.grace)?;
        Some(target.started.saturating_add(at))
    }

    fn claim_delivered_notice(&mut self, now: u64) -> Result<Option<HoldNoticeRequest>, String> {
        let due = |notice: &HoldNotice| notice.delivered_due().is_some_and(|due| due <= now);
        let Some(at) = self.snapshot.hold_notices.iter().position(due) else {
            return Ok(None);
        };
        let mut next = self.snapshot.clone();
        let notice = &mut next.hold_notices[at];
        if notice.message_id.is_some() && notice.pending != Some(DELIVERED_STAGE) {
            notice.stage = DELIVERED_STAGE;
            notice.pending = Some(DELIVERED_STAGE);
            notice.tries = 0;
        } else {
            notice.tries = notice.tries.saturating_add(1);
        }
        let budget = RetryBudget::Attempts {
            used: notice.tries.into(),
            cap: DELIVERED_TRY_CAP,
        };
        let retry = resolve(Failure::Transient(budget), |alarm| {
            tracing::warn!(
                input_message_id = notice.identity.primary,
                notice_message_id = ?notice.message_id,
                ?alarm,
                "delivered input's delay notice left unedited"
            );
        });
        if retry != Disposition::RetryWithCap {
            next.hold_notices.remove(at);
            self.commit(next)?;
            return Ok(None);
        }
        notice.next_try_ms = Some(now.saturating_add(backoff(notice.tries)));
        let request = HoldNoticeRequest {
            member: RefusedMember {
                identity: notice.identity.clone(),
                fingerprint: notice.fingerprint.clone(),
            },
            started_at_ms: *notice.started_at_ms.get_or_insert(now),
            stage: notice.stage,
            edit: notice.message_id,
            reply_to: notice.reply_to,
            cause: String::new(),
            modal: None,
            delivered: true,
        };
        self.commit(next)?;
        Ok(Some(request))
    }

    /// Claims the notice request due at `now`, in one commit: a due retry of the open request, or
    /// the latest stage whose time came. `None` when nothing is due; a clock gone back skips.
    pub fn claim_hold_notice(&mut self, now: u64) -> Result<Option<HoldNoticeRequest>, String> {
        if let Some(request) = self.claim_delivered_notice(now)? {
            return Ok(Some(request));
        }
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
        notice.reply_to = target.reply_to;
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
            delivered: false,
        };
        match at {
            Some(at) => next.hold_notices[at] = notice,
            None => next.hold_notices.push(notice),
        }
        self.commit(next)?;
        Ok(Some(request))
    }

    pub fn finish_hold_notice(
        &mut self,
        request: &HoldNoticeRequest,
        posted: Option<u64>,
    ) -> Result<bool, String> {
        let mut next = self.snapshot.clone();
        let Some(at) = (next.hold_notices.iter()).position(|n| n.names(&request.member)) else {
            return Ok(false);
        };
        let notice = &mut next.hold_notices[at];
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
        if request.stage == DELIVERED_STAGE {
            next.hold_notices.remove(at);
        }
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
            reply_to: None,
            delivered: false,
        }
    }

    fn delivered_due(&self) -> Option<u64> {
        self.delivered.then(|| self.next_try_ms.unwrap_or(0))
    }

    pub(super) fn names(&self, member: &RefusedMember) -> bool {
        self.identity == member.identity && self.fingerprint == member.fingerprint
    }
}

fn execution(bind: &AdmissionBind) -> Option<&serde_json::Value> {
    bind.context.as_ref().and_then(|c| c.execution.as_ref())
}

impl SnapshotV2 {
    fn hold_notice(&self, member: &RefusedMember) -> Option<&HoldNotice> {
        self.hold_notices.iter().find(|notice| notice.names(member))
    }

    pub(super) fn deliver_hold_notices(&mut self, originals: &[QueueIdentity]) {
        self.hold_notices.retain_mut(|notice| {
            notice.delivered |= originals.contains(&notice.identity);
            !notice.delivered || notice.pending.is_some() || notice.message_id.is_some()
        });
    }

    pub(super) fn prune_hold_notices(&mut self) {
        if self.hold_notices.is_empty() {
            return;
        }
        let head = self.head_injection.iter().flat_map(InputAttempt::members);
        let native = (self.retained_inputs.iter())
            .filter(|entry| entry.native_held())
            .flat_map(|entry| entry.input.members());
        let live: Vec<RefusedMember> = (self.items.iter())
            .chain(head)
            .chain(native)
            .map(refused::refused_member)
            .collect();
        self.hold_notices
            .retain(|notice| notice.delivered || live.iter().any(|member| notice.names(member)));
    }
}
