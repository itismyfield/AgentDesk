use super::super::v2_types::retry_wait::HostRetryBudget;
use super::*;
use crate::services::claude_tui::busy_inject::Screen;
use adk_failure_policy::{Disposition, Failure, RetryBudget, resolve};

const FIRST_WAIT_MS: u64 = 30_000;
const MAX_WAIT_MS: u64 = 300_000;
const IDLE_OBSERVER_RETRIES: u32 = 2;
const HOST_RETRY_CAP: u32 = 5;
const SETUP_RETRY_CAP: u32 = 3;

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

impl RetryWait {
    fn supervised(&self) -> bool {
        self.project_notice_at_ms.is_some() || matches!(self.cause, RetryCause::FirstScreen { .. })
    }

    fn waiting(&self, admissions: u64) -> bool {
        self.waits_at.map_or(self.armed, |at| at == admissions)
    }

    fn due(&self) -> Option<u64> {
        (self.armed && !self.supervised()).then_some(self.due_at_ms)
    }

    fn consume(&mut self) {
        if self.cause != RetryCause::IdleUnobserved {
            self.attempts = self.attempts.saturating_add(1);
        }
        self.armed = false;
        self.waits_at = None;
    }
}

impl Owner {
    pub fn retry_waiting(&self, front: &Front) -> bool {
        let wait = self.snapshot.retry_wait();
        wait.is_some_and(|wait| {
            wait.waiting(self.snapshot.admission_sequence)
                && wait.cause != RetryCause::IdleUnobserved
                && holds(wait, front)
        })
    }

    pub fn retry_waiting_for_recheck(&self, front: &Front) -> bool {
        self.snapshot.retry_wait().is_some_and(|wait| {
            wait.waiting(self.snapshot.admission_sequence) && holds(wait, front)
        })
    }

    pub fn first_screen(&self) -> Option<&str> {
        self.snapshot
            .retry_wait()
            .filter(|wait| wait.armed && wait.supervised())?
            .cause
            .nonce()
    }

    pub fn missing_start(&self, now: u64) -> Option<&str> {
        let wait = self.snapshot.retry_wait()?;
        wait.project_notice_at_ms
            .filter(|at| wait.armed && now >= *at)?;
        wait.cause.nonce()
    }

    pub fn wait_for_project_start(
        &mut self,
        front: &Front,
        cause: RetryCause,
        now: u64,
        started: u64,
    ) -> Result<(), String> {
        let notice_at = started.saturating_add(hold_notice::HOLD_NOTICE_MS[1]);
        self.enter_retry_wait(front, cause, now, Some(notice_at), None)?;
        self.hold_front(front)
    }

    pub fn observe_first_screen(&mut self, nonce: &str, screen: Screen) -> Result<bool, String> {
        let waiting = self.first_screen();
        if screen != Screen::Blocked && waiting != Some(nonce) {
            return Ok(false);
        }
        let Some(front) = self.front() else {
            return Ok(false);
        };
        let now = origin::now_ms();
        match screen {
            Screen::Ready if !self.front_outstanding() => self.disarm(|wait| holds(wait, &front)),
            Screen::Gone
                if self
                    .snapshot
                    .retry_wait()
                    .is_some_and(|wait| wait.project_notice_at_ms.is_some()) =>
            {
                let mut next = self.snapshot.clone();
                next.retry_wait_mut().ok_or("missing start wait")?.consume();
                self.commit(next)?;
                Ok(true)
            }
            Screen::Gone => {
                self.retain_host_front(&front, now, "first_screen_closed")?;
                Ok(true)
            }
            Screen::Blocked if waiting.is_none() => {
                let cause = RetryCause::FirstScreen {
                    nonce: nonce.to_owned(),
                };
                self.enter_retry_wait(&front, cause, now, None, None)?;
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
            self.enter_retry_wait(front, RetryCause::IdleUnobserved, now, None, None)?;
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

    pub fn enter_retry_wait_claimed(
        &mut self,
        (front, number): (&Front, u64),
        cause: RetryCause,
        now: u64,
    ) -> Result<Option<u64>, String> {
        if !self.owns_claim(front, number) {
            return Ok(None);
        }
        self.enter_retry_wait(front, cause, now, None, None)
    }

    pub fn retry_setup_claimed(
        &mut self,
        (front, number): (&Front, u64),
        now: u64,
        reason: Option<&'static str>,
    ) -> Result<(), String> {
        if self.owns_claim(front, number) {
            self.enter_retry_wait(front, RetryCause::AcpSetup, now, None, reason)?;
        }
        Ok(())
    }

    fn setup_notice_input(&self) -> Option<(&PendingQueueItem, &str)> {
        use crate::domain::human_input::is_real_discord_message_id_value as real;
        let snapshot = &self.snapshot;
        let wait = snapshot.retry_wait()?;
        let reason = wait
            .owed_notice
            .as_deref()
            .filter(|_| wait.waiting(snapshot.admission_sequence))?;
        if let Some((notice, input)) = snapshot
            .setup_notices
            .iter()
            .filter(|n| !n.delivered)
            .find_map(|n| {
                snapshot
                    .items
                    .iter()
                    .find(|i| i.message_id == n.watching)
                    .map(|i| (n, i))
            })
        {
            return (!notice.enqueued && notice.original == input.message_id)
                .then_some((input, reason));
        }
        let newest = (0..snapshot.items.len())
            .rev()
            .find(|index| self.person_at(*index) && real(snapshot.items[*index].message_id));
        Some((snapshot.items.get(newest.unwrap_or(0))?, reason))
    }

    pub fn owed_setup_notice(&mut self) -> Result<Option<serde_json::Value>, String> {
        use super::super::v2_types::retry_wait::SetupNotice;
        let Some((input, reason)) = self.setup_notice_input() else {
            return Ok(None);
        };
        let id = input.message_id;
        let entry = RetainedInput::unattempted(input, reason.into(), None, false);
        let value = serde_json::to_value(entry).map_err(|error| error.to_string())?;
        if !self.snapshot.setup_notices.iter().any(|n| n.original == id) {
            let mut next = self.snapshot.clone();
            next.setup_notices.push(SetupNotice {
                original: id,
                watching: id,
                enqueued: false,
                delivered: false,
            });
            self.commit(next)?;
        }
        Ok(Some(value))
    }

    pub fn setup_notice_sent(&mut self, message: u64) -> Result<(), String> {
        let clear_wait = self
            .setup_notice_input()
            .is_some_and(|(i, _)| i.message_id == message);
        let mut next = self.snapshot.clone();
        let Some(n) = next
            .setup_notices
            .iter_mut()
            .find(|n| n.original == message && !n.enqueued)
        else {
            return Ok(());
        };
        n.enqueued = true;
        if clear_wait && let Some(wait) = next.retry_wait_mut() {
            wait.owed_notice = None;
        }
        self.commit(next)
    }

    pub fn watched_setup_inputs(&self) -> impl Iterator<Item = u64> + '_ {
        self.snapshot
            .setup_notices
            .iter()
            .filter(|n| !n.delivered)
            .map(|n| n.watching)
    }

    pub fn setup_inputs_delivered(&mut self, messages: &[u64]) -> Result<bool, String> {
        let mut notices = self
            .snapshot
            .setup_notices
            .iter()
            .filter(|n| messages.contains(&n.watching))
            .peekable();
        if notices.peek().is_none() {
            return Ok(false);
        }
        if notices.any(|n| !n.delivered) {
            let mut next = self.snapshot.clone();
            for &message in messages {
                next.deliver_setup_input(message);
            }
            self.commit(next)?;
        }
        Ok(true)
    }

    pub fn has_delivered_setup_notice(&self) -> bool {
        self.snapshot.setup_notices.iter().any(|n| n.delivered)
    }

    pub fn delivered_setup_notices(&self) -> Vec<u64> {
        self.snapshot
            .setup_notices
            .iter()
            .filter(|n| n.delivered)
            .map(|n| n.original)
            .collect()
    }

    pub fn setup_notice_cleared(&mut self, original: u64) -> Result<(), String> {
        if !self
            .snapshot
            .setup_notices
            .iter()
            .any(|n| n.delivered && n.original == original)
        {
            return Ok(());
        }
        let mut next = self.snapshot.clone();
        next.setup_notices
            .retain(|n| !(n.delivered && n.original == original));
        self.commit(next)
    }

    pub fn resume_setup_wait(&mut self) -> Result<bool, String> {
        let mut next = self.snapshot.clone();
        if !next.resume_setup() {
            return Ok(false);
        }
        self.commit(next)?;
        Ok(true)
    }

    fn enter_retry_wait(
        &mut self,
        front: &Front,
        cause: RetryCause,
        now: u64,
        project_notice_at_ms: Option<u64>,
        reason: Option<&'static str>,
    ) -> Result<Option<u64>, String> {
        let member = refused::refused_member(&front.1);
        let matches_front = |ticket: &Option<String>, stored: &RefusedMember| {
            ticket == &front.0 && stored == &member
        };
        let previous = self
            .snapshot
            .retry_wait()
            .filter(|wait| matches_front(&wait.ticket, &wait.front));
        let setup = cause == RetryCause::AcpSetup;
        let used = self
            .snapshot
            .front_retry()
            .and_then(|retry| retry.host_retries.as_ref())
            .filter(|budget| matches_front(&budget.ticket, &budget.front))
            .map_or(0, |budget| budget.issued);
        let same_at_max =
            previous.is_some_and(|wait| wait.cause == cause && unproven_at_max_delay(wait));
        let cap = if setup {
            SETUP_RETRY_CAP
        } else {
            HOST_RETRY_CAP + u32::from(same_at_max)
        };
        let idle_observer = cause == RetryCause::IdleUnobserved;
        let first_screen =
            project_notice_at_ms.is_some() || matches!(cause, RetryCause::FirstScreen { .. });
        let capped = !idle_observer
            && !first_screen
            && resolve(
                Failure::Transient(RetryBudget::Attempts { used, cap }),
                |alarm| {
                    tracing::warn!(
                        channel_id = ?front.1.channel_id, message_id = front.1.message_id,
                        ?alarm, "input host retry cap reached; unchanged authority"
                    )
                },
            ) == Disposition::Halt;
        let parked = capped && setup && self.person_at(0);
        if capped && !parked {
            self.retain_host_front(front, now, reason.unwrap_or("host_retry_cap"))?;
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
        if first_screen || setup {
            next.end_episode(&member);
        }
        let waits_at = setup.then_some(next.admission_sequence);
        let retry = next.items[0]
            .entry
            .retry
            .get_or_insert_with(Default::default);
        let backoff = retry_delay(attempts);
        let attempts = attempts.saturating_add(u32::from(idle_observer));
        if !idle_observer && !first_screen && !parked {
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
            project_notice_at_ms,
            attempts,
            armed: !parked,
            waits_at,
            owed_notice: parked
                .then(|| format!("readiness_cap: {}", reason.unwrap_or("setup_failed"))),
        });
        self.commit(next)?;
        if first_screen {
            self.granted = None;
            return Ok(Some(wait_seq));
        }
        self.revoke_front();
        if setup {
            self.granted = None;
        }
        self.held = Some(front.1.message_id);
        Ok((!parked).then_some(wait_seq))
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
        self.snapshot.retry_wait().and_then(RetryWait::due)
    }
}

impl SnapshotV2 {
    pub(super) fn deliver_setup_input(&mut self, message: u64) {
        for n in &mut self.setup_notices {
            n.delivered |= n.watching == message;
        }
    }

    pub(super) fn deliver_setup_members(&mut self, members: &[QueueIdentity]) {
        if self.setup_notices.is_empty() {
            return;
        }
        for id in members {
            self.deliver_setup_input(id.primary);
            for source in &id.sources {
                self.deliver_setup_input(source.message_id);
            }
        }
    }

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
        if let Some(wait) = self
            .retry_wait_mut()
            .filter(|wait| wait.due().is_some_and(|due| due <= now))
        {
            wait.consume();
        }
    }

    pub(super) fn resume_setup(&mut self) -> bool {
        let Some(wait) = self.retry_wait_mut().filter(|wait| wait.waits_at.is_some()) else {
            return false;
        };
        (wait.armed, wait.waits_at, wait.owed_notice) = (false, None, None);
        true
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
