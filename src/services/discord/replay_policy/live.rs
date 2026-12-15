//! What one live attempt was seen to do, and the evidence a complete observation can give.

use crate::db::replay_disposition::write::ExactAttempt;
use crate::domain::replay_evidence::live::issuer;
pub use crate::domain::replay_evidence::{
    TerminalKind,
    live::{NoEffectEvidence, TerminalEvidence},
};
use crate::services::agent_protocol::StreamMessage;
use std::sync::Mutex;
pub(crate) mod issuer_key;
pub(crate) mod seal;

#[cfg(any(test, feature = "test-support"))]
pub fn can_activate_for_test(
    provider: crate::services::provider::ProviderKind,
    driver: crate::services::provider_hosting::ProviderSessionDriver,
    runtime: Option<crate::services::agent_protocol::RuntimeHandoffKind>,
) -> bool {
    seal::can_activate(provider, driver, runtime)
}
mod tap;
pub use tap::RawTap;

/// Activity after start that makes an automatic rerun unsafe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activity {
    Output,
    Tool,
    Unclassified,
}

/// One raw fact from the attempt's reader, recorded before any parsing decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    StdoutEof,
    /// The child's wait result; a failed wait leaves the observation broken.
    Exited {
        waited: bool,
    },
    StderrDrained,
    /// A malformed record, read or send error, dropped receiver, stderr error or cancellation.
    Broken,
    Activity(Activity),
    Terminal(TerminalKind),
}

impl Seen {
    fn terminal(&self) -> Option<TerminalKind> {
        match self {
            Self::Terminal(kind) => Some(*kind),
            _ => None,
        }
    }

    fn activity(&self) -> bool {
        matches!(self, Self::Activity(_))
    }

    /// What one parsed stdout record shows; only the `result` record is the provider's terminal.
    fn of_record(record_type: &str, message: Option<&StreamMessage>) -> Option<Self> {
        use StreamMessage as M;
        Some(match message {
            Some(M::Done { .. }) if record_type == "result" => Self::Terminal(TerminalKind::Done),
            Some(M::Error { .. }) if record_type == "result" => Self::Terminal(TerminalKind::Error),
            Some(M::Text { .. } | M::Thinking { .. }) => Self::Activity(Activity::Output),
            Some(M::ToolUse { .. } | M::ToolResult { .. }) => Self::Activity(Activity::Tool),
            Some(M::TaskNotification { .. }) | None => Self::Activity(Activity::Unclassified),
            Some(_) => return None,
        })
    }
}

/// Raw record of one exact attempt; an incomplete record never reads as an empty one.
#[derive(Debug, Clone)]
pub struct RawObservation {
    receipt_id: i64,
    nonce: String,
    seen: Vec<Seen>,
    seal: seal::Seal,
}

impl RawObservation {
    fn new(attempt: &ExactAttempt) -> Self {
        Self {
            receipt_id: attempt.receipt_id(),
            nonce: attempt.nonce().to_string(),
            seen: Vec::new(),
            seal: seal::Seal::default(),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn for_attempt(attempt: &ExactAttempt) -> Self {
        let mut observation = Self::new(attempt);
        observation.seal = seal::Seal::fixture();
        observation
    }

    fn append(&mut self, seen: Seen) {
        self.seen.push(seen);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn record(&mut self, seen: Seen) {
        self.append(seen);
    }

    /// The reader has nothing more to add: stdout ended, the child was waited and stderr drained,
    /// or the record broke.
    fn finished(&self) -> bool {
        self.seal.closed || self.seen.contains(&Seen::Broken)
    }

    fn complete(&self) -> bool {
        self.seal.complete()
            && [
                Seen::StdoutEof,
                Seen::Exited { waited: true },
                Seen::StderrDrained,
            ]
            .iter()
            .all(|needed| self.seen.contains(needed))
            && !self
                .seen
                .iter()
                .any(|seen| matches!(seen, Seen::Broken | Seen::Exited { waited: false }))
    }

    fn terminals(&self) -> Vec<TerminalKind> {
        self.seen.iter().filter_map(Seen::terminal).collect()
    }

    fn active(&self) -> bool {
        self.seen.iter().any(Seen::activity)
    }

    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub fn seen_for_test(&self) -> &[Seen] {
        &self.seen
    }

    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub fn complete_for_test(&self) -> bool {
        self.complete()
    }

    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub fn active_for_test(&self) -> bool {
        self.active()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn terminal_evidence_for_test(&self) -> Option<TerminalEvidence> {
        self.terminal_evidence()
    }

    /// Normal-classification evidence: a complete observation with exactly one provider terminal.
    pub(crate) fn terminal_evidence(&self) -> Option<TerminalEvidence> {
        match self.terminals().as_slice() {
            [kind] if self.complete() => Some(issuer::terminal(
                issuer_key::ObservationKey(()),
                self.receipt_id,
                self.nonce.clone(),
                *kind,
            )),
            _ => None,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn no_effect_evidence_for_test(&self) -> Option<NoEffectEvidence> {
        self.no_effect_evidence()
    }

    /// No-effect evidence: complete, no activity at all, and no successful provider turn.
    pub(crate) fn no_effect_evidence(&self) -> Option<NoEffectEvidence> {
        let finished_turn = self.terminals().contains(&TerminalKind::Done);
        (self.complete() && !self.active() && !finished_turn).then(|| {
            issuer::no_effect(
                issuer_key::ObservationKey(()),
                self.receipt_id,
                self.nonce.clone(),
            )
        })
    }

    pub(crate) fn hold_reason(&self) -> &'static str {
        if self.active() {
            "activity after start"
        } else {
            "incomplete or unclassified observation"
        }
    }
}

/// How a protected attempt's terminal was settled; only `Ordinary` admits ordinary effects.
mod verdict {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Verdict {
        Ordinary,
        Retried,
        Held,
    }
}

#[cfg(not(any(test, feature = "test-support")))]
pub(crate) use verdict::Verdict;
#[cfg(any(test, feature = "test-support"))]
pub use verdict::Verdict;

/// The in-process record of one started protected attempt. Only the token of the executor that
/// spent its start permit carries one, so a restored or foreign turn never decides with it.
#[derive(Debug)]
pub struct LiveAttempt {
    attempt: Mutex<Option<ExactAttempt>>,
    observation: Mutex<RawObservation>,
    recorded: tokio::sync::Notify,
    verdict: Mutex<Option<Verdict>>,
    /// The bridge saw a stale resume; only the stale-resume decision may judge this attempt.
    stale: std::sync::atomic::AtomicBool,
    /// Facts a test records between a decision's state check and its wait.
    #[cfg(test)]
    pub(crate) after_check: Mutex<Vec<Seen>>,
}

impl LiveAttempt {
    pub fn new(attempt: ExactAttempt) -> Self {
        Self {
            observation: Mutex::new(RawObservation::new(&attempt)),
            attempt: Mutex::new(Some(attempt)),
            recorded: tokio::sync::Notify::new(),
            verdict: Mutex::new(None),
            stale: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            after_check: Mutex::new(Vec::new()),
        }
    }

    fn record_fact(&self, seen: Seen) {
        lock(&self.observation).append(seen);
        self.recorded.notify_waiters();
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn take_for_decision_for_test(
        &self,
        wait: std::time::Duration,
    ) -> Option<(ExactAttempt, RawObservation)> {
        self.take_for_decision(wait).await
    }

    /// Hands the attempt to its one decision once the reader finished, or what it saw by `wait`.
    pub(crate) async fn take_for_decision(
        &self,
        wait: std::time::Duration,
    ) -> Option<(ExactAttempt, RawObservation)> {
        self.take(wait, false).await
    }

    pub(super) async fn take_for_terminal(
        &self,
        wait: std::time::Duration,
    ) -> Option<(ExactAttempt, RawObservation)> {
        self.take(wait, true).await
    }

    async fn take(
        &self,
        wait: std::time::Duration,
        terminal: bool,
    ) -> Option<(ExactAttempt, RawObservation)> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            // Registered before the state check, so a fact recorded after the check still wakes it.
            let recorded = self.recorded.notified();
            tokio::pin!(recorded);
            recorded.as_mut().enable();
            let finished = lock(&self.observation).finished();
            #[cfg(test)]
            {
                let injected = std::mem::take(&mut *lock(&self.after_check));
                if !injected.is_empty() {
                    for seen in injected {
                        self.record_fact(seen);
                    }
                    lock(&self.observation).seal.closed = true;
                    self.recorded.notify_waiters();
                }
            }
            if finished || tokio::time::timeout_at(deadline, recorded).await.is_err() {
                break;
            }
        }
        let mut attempt = lock(&self.attempt);
        let observation = lock(&self.observation).clone();
        if self.verdict().is_some()
            || (terminal && self.stale() && observation.no_effect_evidence().is_some())
        {
            return None;
        }
        Some((attempt.take()?, observation))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn record(&self, seen: Seen) {
        lock(&self.observation).seal = seal::Seal::fixture();
        self.record_fact(seen);
    }

    #[cfg(test)]
    pub(super) fn fixture_pending(&self) {
        lock(&self.observation).seal.closed = false;
    }

    pub(crate) fn settle(&self, verdict: Verdict) {
        *lock(&self.verdict) = Some(verdict);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn verdict_for_test(&self) -> Option<Verdict> {
        self.verdict()
    }

    pub(crate) fn verdict(&self) -> Option<Verdict> {
        *lock(&self.verdict)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn mark_stale_for_test(&self) {
        self.mark_stale()
    }

    pub(crate) fn mark_stale(&self) {
        self.stale.store(true, std::sync::atomic::Ordering::Release);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn stale_for_test(&self) -> bool {
        self.stale()
    }

    pub(crate) fn stale(&self) -> bool {
        self.stale.load(std::sync::atomic::Ordering::Acquire)
    }

    /// A copy of what the reader recorded so far.
    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub fn observation_for_test(&self) -> RawObservation {
        lock(&self.observation).clone()
    }

    /// The receipt ID and nonce of the attempt not yet handed to a decision, if any.
    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub fn attempt_identity_for_test(&self) -> Option<(i64, String)> {
        lock(&self.attempt)
            .as_ref()
            .map(|attempt| (attempt.receipt_id(), attempt.nonce().to_string()))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

pub fn permits_exact_retry(
    provider: &crate::services::provider::ProviderKind,
    driver: crate::services::provider_hosting::ProviderSessionDriver,
    runtime: &str,
) -> bool {
    runtime == "owned_direct" && seal::can_activate(provider.clone(), driver, None)
}
