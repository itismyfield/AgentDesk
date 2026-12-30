use super::super::v2_types::retry_wait::HostRetryBudget;
use super::*;
use crate::services::claude_tui::busy_inject::Screen;
use adk_failure_policy::{Disposition, Failure, RetryBudget, resolve};

const FIRST_WAIT_MS: u64 = 30_000;
const MAX_WAIT_MS: u64 = 300_000;
const IDLE_OBSERVER_RETRIES: u32 = 2;
const HOST_RETRY_CAP: u32 = 5;

fn retry_delay(attempts: u32) -> u64 {
    (FIRST_WAIT_MS << attempts.min(8)).min(MAX_WAIT_MS)
}

fn unproven_at_max_delay(wait: &RetryWait) -> bool {
    !wait.armed
        && matches!(wait.cause, RetryCause::PendingUnproven { .. })
        && retry_delay(wait.attempts.saturating_sub(1)) == MAX_WAIT_MS
}

pub(super) use super::super::v2_types::retry_wait::RetryCause;
pub(super) use super::super::v2_types::retry_wait::RetryWait;

fn holds(wait: &RetryWait, front: &Front) -> bool {
    wait.ticket == front.0 && wait.front == refused::refused_member(&front.1)
}

impl Owner {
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

    pub fn retry_waiting_for_recheck(&self, front: &Front) -> bool {
        self.snapshot
            .retry_wait()
            .is_some_and(|wait| wait.armed && holds(wait, front))
    }

    pub fn first_screen(&self) -> Option<&str> {
        let wait = self.snapshot.retry_wait()?;
        match &wait.cause {
            RetryCause::FirstScreen { nonce, .. } if wait.armed => Some(nonce),
            _ => None,
        }
    }

    pub fn missing_start(&self) -> Option<&str> {
        let wait = self.snapshot.retry_wait()?;
        match &wait.cause {
            RetryCause::FirstScreen {
                nonce,
                missing_start: true,
            } if wait.armed => Some(nonce),
            _ => None,
        }
    }

    pub fn observe_first_screen(&mut self, nonce: &str, screen: Screen) -> Result<bool, String> {
        let waiting = self.first_screen();
        if !matches!(screen, Screen::Blocked | Screen::Unknown) && waiting != Some(nonce) {
            return Ok(false);
        }
        let Some(front) = self.front() else {
            return Ok(false);
        };
        let now = origin::now_ms();
        match screen {
            Screen::Ready if !self.front_outstanding() => self.disarm(|wait| holds(wait, &front)),
            Screen::Gone => {
                self.retain_host_front(&front, now, "first_screen_closed")?;
                Ok(true)
            }
            Screen::Blocked | Screen::Unknown if waiting.is_none() => {
                let cause = RetryCause::FirstScreen {
                    nonce: nonce.to_owned(),
                    missing_start: screen == Screen::Unknown,
                };
                self.enter_retry_wait(&front, cause, now)?;
                Ok(false)
            }
            _ => Ok(false),
        }
    }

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

    pub fn enter_retry_wait_granted(
        &mut self,
        (front, grant): (&Front, u64),
        cause: RetryCause,
        now: u64,
    ) -> Result<Option<u64>, String> {
        let granted = self.grant_number_of(front) == Some(grant)
            && self
                .front()
                .is_some_and(|current| is_front(&current, front));
        if !granted {
            return Ok(None);
        }
        self.enter_retry_wait(front, cause, now)
    }

    pub fn enter_retry_wait_claimed(
        &mut self,
        (front, number): (&Front, u64),
        cause: RetryCause,
        now: u64,
    ) -> Result<Option<u64>, String> {
        if !self.owns_claim(front, number) {
            return Ok(None);
        }
        self.enter_retry_wait(front, cause, now)
    }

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
        let first_screen = matches!(cause, RetryCause::FirstScreen { .. });
        if !idle_observer
            && !first_screen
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
            self.retain_host_front(front, now, "host_retry_cap")?;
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
        if first_screen {
            next.end_episode(&member);
        }
        let retry = next.items[0]
            .entry
            .retry
            .get_or_insert_with(Default::default);
        let backoff = retry_delay(attempts);
        let attempts = attempts.saturating_add(u32::from(idle_observer));
        if !idle_observer && !first_screen {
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
        if first_screen {
            self.granted = None;
            return Ok(Some(wait_seq));
        }
        self.revoke_front();
        self.held = Some(front.1.message_id);
        Ok(Some(wait_seq))
    }

    pub fn release_retry_wait(&mut self, message: u64, wait_seq: u64) -> Result<bool, String> {
        self.disarm(|wait| wait.wait_seq == wait_seq && wait.front.identity.primary == message)
    }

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

    pub(crate) fn never_started_close_qualified(&self, front: &Front, nonce: &str) -> bool {
        self.snapshot.retry_wait().is_some_and(|wait| {
            holds(wait, front)
                && wait.attempts >= 1
                && matches!(&wait.cause, RetryCause::PendingUnproven { nonce: n }
                    | RetryCause::PendingUnstarted { nonce: n }
                    | RetryCause::OwnLaunchTimeout { nonce: n } if n == nonce)
        })
    }

    pub fn never_started_close_claimed(&self, (front, number): (&Front, u64)) -> Option<String> {
        self.never_started_close_cause((front, number))?
            .nonce()
            .map(str::to_owned)
    }

    pub fn never_started_close_cause(&self, (front, number): (&Front, u64)) -> Option<&RetryCause> {
        let cause = &self.snapshot.retry_wait()?.cause;
        let current = self.owns_claim(front, number);
        (current && self.never_started_close_qualified(front, cause.nonce()?)).then_some(cause)
    }

    pub fn pending_unproven_notice_due(&self, claim: (&Front, u64)) -> bool {
        let wait = self.snapshot.retry_wait();
        self.never_started_close_cause(claim).is_some()
            && wait.is_some_and(unproven_at_max_delay)
            && !self.snapshot.ops_queued(0)
    }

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

    pub(super) fn retry_due(&self) -> Option<u64> {
        let wait = self.snapshot.retry_wait();
        wait.filter(|wait| wait.armed && self.first_screen().is_none())
            .map(|wait| wait.due_at_ms)
    }
}

impl SnapshotV2 {
    pub(super) fn front_ticket(&self) -> Option<String> {
        self.items
            .first()?
            .matching_queued_binds()
            .find_map(|bind| {
                let (ticket, _) = bind.receipt.strip_prefix("tk:")?.rsplit_once(':')?;
                Some(ticket.to_owned())
            })
    }

    pub(super) fn consume_retry_due(&mut self, now: u64) {
        let due = self.retry_wait_mut();
        if let Some(wait) = due.filter(|wait| {
            wait.armed
                && !matches!(wait.cause, RetryCause::FirstScreen { .. })
                && now >= wait.due_at_ms
        }) {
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
