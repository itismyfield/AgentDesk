//! The owner's retry wait: a front refused for a cause a later look may clear waits unclaimed for
//! its due or for a read of that cause; until then the drive grants it nothing.
#[cfg(unix)]
use super::super::v2_types::retry_wait::HostRetryBudget;
use super::*;
#[cfg(unix)]
use adk_failure_policy::{Disposition, Failure, RetryBudget, resolve};

/// The first wait; each due the front consumes doubles it, up to `MAX_WAIT_MS`.
#[cfg(unix)]
const FIRST_WAIT_MS: u64 = 30_000;
#[cfg(unix)]
const MAX_WAIT_MS: u64 = 300_000;
#[cfg(unix)]
const IDLE_OBSERVER_RETRIES: u32 = 2;
#[cfg(unix)]
const HOST_RETRY_CAP: u32 = 5;

#[cfg(unix)]
fn retry_delay(attempts: u32) -> u64 {
    (FIRST_WAIT_MS << attempts.min(8)).min(MAX_WAIT_MS)
}

#[cfg(unix)]
fn unproven_at_max_delay(wait: &RetryWait) -> bool {
    !wait.armed
        && matches!(wait.cause, RetryCause::PendingUnproven { .. })
        && retry_delay(wait.attempts.saturating_sub(1)) == MAX_WAIT_MS
}

pub(super) use super::super::v2_types::retry_wait::RetryCause;
pub(super) use super::super::v2_types::retry_wait::RetryWait;

/// Whether `wait` is the wait of exactly this front: its slot's ticket and original.
fn holds(wait: &RetryWait, front: &Front) -> bool {
    wait.ticket == front.0 && wait.front == refused::refused_member(&front.1)
}

impl Owner {
    /// Whether `front` sits in an armed wait, which its grant waits out.
    pub fn retry_waiting(&self, front: &Front) -> bool {
        let wait = self.snapshot.retry_wait();
        wait.is_some_and(|wait| {
            wait.armed
                && !matches!(
                    wait.cause,
                    RetryCause::IdleUnobserved | RetryCause::AcpSetup
                )
                && holds(wait, front)
        })
    }

    /// Timer rechecks also wait out an idle-observer deadline. Explicit wakes can see an observer.
    #[cfg(unix)]
    pub fn retry_waiting_for_recheck(&self, front: &Front) -> bool {
        self.snapshot
            .retry_wait()
            .is_some_and(|wait| wait.armed && holds(wait, front))
    }

    /// Retry a missing observer even without an attachment wake. Under the staged policy the
    /// original's readiness deadline settles it after the automatic retries stop.
    #[cfg(unix)]
    pub fn retry_idle_observer(
        &mut self,
        front: &Front,
        now: u64,
        staged: bool,
    ) -> Result<bool, String> {
        if !self.claimed(front.1.message_id, front) {
            return Ok(false);
        }
        let used = self
            .snapshot
            .retry_wait()
            .filter(|wait| holds(wait, front) && wait.cause == RetryCause::IdleUnobserved)
            .map_or(0, |wait| wait.attempts);
        let decision = resolve(
            Failure::Transient(RetryBudget::Attempts {
                used,
                cap: IDLE_OBSERVER_RETRIES,
            }),
            |alarm| {
                tracing::warn!(
                    channel_id = ?front.1.channel_id, message_id = front.1.message_id, ?alarm,
                    "input idle observer retry cap reached"
                )
            },
        );
        if decision == Disposition::RetryWithCap {
            self.enter_retry_wait(front, RetryCause::IdleUnobserved, now)?;
            return Ok(true);
        }
        if staged {
            self.disarm(|wait| holds(wait, front) && wait.cause == RetryCause::IdleUnobserved)?;
        } else {
            let hold = self.hold_readiness(front, "idle_unobserved", now)?;
            self.retain_capped_front(&hold, now)?;
        }
        Ok(false)
    }

    /// The grant `grant` of `front`, refused before any claim, waits as `cause`; it is spent.
    #[cfg(unix)]
    pub fn enter_retry_wait_granted(
        &mut self,
        (front, grant): (&Front, u64),
        cause: RetryCause,
        now: u64,
    ) -> Result<Option<u64>, String> {
        let granted = grant == self.grant_number
            && self.front_claim.is_none()
            && (self.front_grant.as_ref()).is_some_and(|g| is_front(g, front))
            && self
                .front()
                .is_some_and(|current| is_front(&current, front));
        if !granted {
            return Ok(None);
        }
        self.enter_retry_wait(front, cause, now)
    }

    /// The current claim `number` of `front`, refused before any reserve, waits as `cause`; the
    /// claim is withdrawn.
    #[cfg(unix)]
    pub fn enter_retry_wait_claimed(
        &mut self,
        (front, number): (&Front, u64),
        cause: RetryCause,
        now: u64,
    ) -> Result<Option<u64>, String> {
        if number != self.claim_number || !self.claimed(front.1.message_id, front) {
            return Ok(None);
        }
        self.enter_retry_wait(front, cause, now)
    }

    #[cfg(unix)]
    fn enter_retry_wait(
        &mut self,
        front: &Front,
        cause: RetryCause,
        now: u64,
    ) -> Result<Option<u64>, String> {
        let member = refused::refused_member(&front.1);
        let matches_front = |ticket: &Option<String>, stored: &RefusedMember| {
            ticket == &front.0 && stored == &member
        };
        let previous = self
            .snapshot
            .retry_wait()
            .filter(|wait| matches_front(&wait.ticket, &wait.front));
        if cause == RetryCause::AcpSetup
            && let Some(wait) = previous.filter(|wait| wait.armed && wait.cause == cause)
        {
            let wait_seq = wait.wait_seq;
            self.revoke_front();
            self.held = Some(front.1.message_id);
            return Ok(Some(wait_seq));
        }
        let used = self
            .snapshot
            .front_retry()
            .and_then(|retry| retry.host_retries.as_ref())
            .filter(|budget| matches_front(&budget.ticket, &budget.front))
            .map_or(0, |budget| budget.issued);
        let same_at_max =
            previous.is_some_and(|wait| wait.cause == cause && unproven_at_max_delay(wait));
        let cap = HOST_RETRY_CAP + u32::from(same_at_max);
        let idle_observer = cause == RetryCause::IdleUnobserved;
        if !idle_observer
            && resolve(
                Failure::Transient(RetryBudget::Attempts { used, cap }),
                |alarm| {
                    tracing::warn!(
                        channel_id = ?front.1.channel_id, message_id = front.1.message_id,
                        ?alarm, "input host retry cap reached; unchanged authority"
                    )
                },
            ) == Disposition::Halt
        {
            self.retain_host_retry_front(front, now)?;
            return Ok(None);
        }

        let attempts = previous
            .filter(|wait| match cause.nonce() {
                Some(nonce) => wait.cause.nonce() == Some(nonce),
                None => wait.cause == cause,
            })
            .map_or(0, |wait| wait.attempts);
        let mut next = self.snapshot.clone();
        let wait_seq = next
            .retry
            .seq
            .checked_add(1)
            .ok_or("retry sequence exhausted")?;
        next.retry.seq = wait_seq;
        let retry = next.items[0]
            .entry
            .retry
            .get_or_insert_with(Default::default);
        let backoff = retry_delay(attempts);
        let attempts = attempts.saturating_add(u32::from(idle_observer));
        if !idle_observer {
            retry.host_retries = Some(HostRetryBudget {
                ticket: front.0.clone(),
                front: member.clone(),
                issued: used.saturating_add(1),
            });
        }
        retry.wait = Some(RetryWait {
            ticket: front.0.clone(),
            front: member,
            wait_seq,
            cause,
            due_at_ms: now.saturating_add(backoff),
            attempts,
            armed: true,
        });
        self.commit(next)?;
        self.revoke_front();
        self.held = Some(front.1.message_id);
        Ok(Some(wait_seq))
    }

    /// A read that cleared the cause front `message` waits on ends that armed wait `wait_seq`
    /// early; a read left by another wait, or of a held root recovery, changes nothing.
    #[cfg(unix)]
    pub fn release_retry_wait(&mut self, message: u64, wait_seq: u64) -> Result<bool, String> {
        self.disarm(|wait| {
            wait.wait_seq == wait_seq
                && wait.front.identity.primary == message
                && wait.cause != RetryCause::RootRecoveryHeld
        })
    }

    /// The restart reader retired the held root recovery: only a wait held on it ends.
    #[cfg(unix)]
    pub fn release_root_recovery_wait(&mut self) -> Result<bool, String> {
        self.disarm(|wait| wait.cause == RetryCause::RootRecoveryHeld)
    }

    #[cfg(unix)]
    fn disarm(&mut self, releases: impl Fn(&RetryWait) -> bool) -> Result<bool, String> {
        let wait = self.snapshot.retry_wait();
        if !wait.is_some_and(|wait| wait.armed && releases(wait)) {
            return Ok(false);
        }
        let mut next = self.snapshot.clone();
        if let Some(wait) = next.retry_wait_mut() {
            wait.armed = false;
        }
        self.commit(next)?;
        Ok(true)
    }

    /// Whether execution `nonce` of `front`, refused as never started, consumed a due: only then
    /// may its pane be closed automatically.
    #[cfg(unix)]
    pub(crate) fn never_started_close_qualified(&self, front: &Front, nonce: &str) -> bool {
        self.snapshot.retry_wait().is_some_and(|wait| {
            holds(wait, front)
                && wait.attempts >= 1
                && matches!(&wait.cause, RetryCause::PendingUnproven { nonce: n }
                    | RetryCause::PendingUnstarted { nonce: n }
                    | RetryCause::OwnLaunchTimeout { nonce: n } if n == nonce)
        })
    }

    /// The execution the current claim `number` of `front` may close as never started: the one
    /// its wait consumed a due on. A claim a later one replaced names none.
    #[cfg(unix)]
    pub fn never_started_close_claimed(&self, (front, number): (&Front, u64)) -> Option<String> {
        self.never_started_close_cause((front, number))?
            .nonce()
            .map(str::to_owned)
    }

    #[cfg(unix)]
    pub fn never_started_close_cause(&self, (front, number): (&Front, u64)) -> Option<&RetryCause> {
        let cause = &self.snapshot.retry_wait()?.cause;
        let current = number == self.claim_number && self.claimed(front.1.message_id, front);
        (current && self.never_started_close_qualified(front, cause.nonce()?)).then_some(cause)
    }

    /// Whether the claimed unproven wait has consumed a due at its maximum delay.
    #[cfg(unix)]
    pub fn pending_unproven_notice_due(&self, claim: (&Front, u64)) -> bool {
        let wait = self.snapshot.retry_wait();
        self.never_started_close_cause(claim).is_some() && wait.is_some_and(unproven_at_max_delay)
    }

    #[cfg(unix)]
    pub fn end_never_started_wait(&mut self, front: &Front, nonce: &str) -> Result<bool, String> {
        if !self.never_started_close_qualified(front, nonce) {
            return Ok(false);
        }
        let mut next = self.snapshot.clone();
        if let Some(retry) = next.items[0].entry.retry.as_mut() {
            retry.wait = None;
        }
        self.commit(next)?;
        Ok(true)
    }

    /// When `tick` next consumes the armed wait's due.
    pub(super) fn retry_due(&self) -> Option<u64> {
        let wait = self.snapshot.retry_wait();
        wait.filter(|wait| wait.armed).map(|wait| wait.due_at_ms)
    }
}

impl SnapshotV2 {
    /// The ticket bound to the queue front's slot; a migrated or partly admitted front has none.
    pub(super) fn front_ticket(&self) -> Option<String> {
        let item = self.queued_digest(0)?;
        self.queued_binds(0).find_map(|b| match &b.at {
            BindAt::Queued { item: at } if *at == item => Some(
                b.receipt
                    .strip_prefix("tk:")?
                    .rsplit_once(':')?
                    .0
                    .to_string(),
            ),
            _ => None,
        })
    }

    /// Consumes the armed wait's due once it passed: one more attempt, and the front may start.
    pub(super) fn consume_retry_due(&mut self, now: u64) {
        let due = self.retry_wait_mut();
        if let Some(wait) = due.filter(|wait| wait.armed && now >= wait.due_at_ms) {
            if wait.cause != RetryCause::IdleUnobserved {
                wait.attempts = wait.attempts.saturating_add(1);
            }
            wait.armed = false;
        }
    }

    fn retry_wait_mut(&mut self) -> Option<&mut RetryWait> {
        self.items.first_mut()?.entry.retry.as_mut()?.wait.as_mut()
    }

    pub(super) fn prune_retry_wait(&mut self) {
        for item in self.items.iter_mut().skip(1) {
            item.entry.retry = None;
        }
        let Some(mut retry) = self
            .items
            .first_mut()
            .and_then(|item| item.entry.retry.take())
        else {
            return;
        };
        if self.head_injection.is_some() {
            return;
        }
        let member = refused::refused_member(&self.items[0]);
        let ticket = self.front_ticket();
        retry.wait = retry
            .wait
            .filter(|wait| wait.ticket == ticket && wait.front == member);
        retry.host_retries = retry
            .host_retries
            .filter(|budget| budget.ticket == ticket && budget.front == member);
        if retry.wait.is_some() || retry.host_retries.is_some() {
            self.items[0].entry.retry = Some(retry);
        }
    }
}
