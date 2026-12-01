use super::*;
use std::collections::HashMap;

/// Why a row was retained without an attempt: its start was refused, or its wait hit the hold cap.
pub(super) const START_REJECTED: &str = "start_rejected: ";
pub(super) const HOLD_CAP_EXCEEDED: &str = "hold_cap_exceeded: ";

impl RetainedInput {
    /// The stored reason of a row that ended without any attempt.
    pub(super) fn attemptless_end(&self) -> Option<&str> {
        let RetainedReason::Rejected { reason, .. } = &self.reason else {
            return None;
        };
        let ended = [START_REJECTED, HOLD_CAP_EXCEEDED]
            .iter()
            .any(|prefix| reason.starts_with(prefix));
        (ended && self.input.attempt.is_none()).then_some(reason)
    }
}

#[derive(Default)]
pub(super) struct Starts {
    failures: HashMap<String, u8>,
    pub(super) closing: Option<serde_json::Value>,
}
impl Owner {
    fn start_key(&self, item: &PendingQueueItem) -> String {
        let identity = sources::identity(item);
        let receipt = self
            .snapshot
            .items
            .iter()
            .position(|i| sources::identity(i) == identity)
            .and_then(|index| {
                self.snapshot
                    .admission_binds
                    .iter()
                    .find_map(|b| match &b.at {
                        BindAt::Queued { index: at, .. } if *at == index => Some(b.receipt.clone()),
                        _ => None,
                    })
            });
        receipt
            .or_else(|| {
                self.snapshot
                    .admission_binds
                    .iter()
                    .find_map(|b| match &b.at {
                        BindAt::Attempt { identity: at, .. } if *at == identity => {
                            Some(b.receipt.clone())
                        }
                        _ => None,
                    })
            })
            .unwrap_or_else(|| {
                serde_json::to_string(&identity).expect("source identity serializes")
            })
    }
    pub(super) fn reset_start_failures(&mut self, members: &[PendingQueueItem]) {
        for member in members {
            let key = self.start_key(member);
            self.starts.failures.remove(&key);
        }
    }
    pub(super) fn retry_member(&self, front: &PendingQueueItem, member: &PendingQueueItem) -> bool {
        if self
            .handoff()
            .is_some_and(|journal| journal.retry_after_ms > 0)
        {
            return false;
        }
        !self.starts.failures.contains_key(&self.start_key(front))
            || self.starts.failures.contains_key(&self.start_key(member))
    }
    // The snapshot publish and runtime rights change in one actor turn, before bridge teardown.
    #[cfg(unix)]
    pub fn start_failed(
        &mut self,
        front: &Front,
        number: u64,
        members: &[PendingQueueItem],
        pin: Option<serde_json::Value>,
        kind: StartFailureKind,
        detail: &str,
    ) -> Result<Option<bool>, String> {
        if self.pending.is_some() {
            return Err("start failure commit requires recovery".into());
        }
        if self.snapshot.head_injection.is_some()
            || number != self.claim_number
            || !self.claimed(front.1.message_id, front)
        {
            return Ok(None);
        }
        if members.is_empty()
            || members
                .iter()
                .zip(&self.snapshot.items)
                .any(|(a, b)| !same(a, b))
            || members.len() > self.snapshot.items.len()
        {
            return Err("start failure members changed".into());
        }
        // The journal's count joins only when this front is the one that spent it.
        let spent = self.handoff().map_or(0, |journal| {
            let spent = journal.spent(&sources::identity(&front.1));
            spent.saturating_add(1).min(u8::MAX as u32) as u8
        });
        let counts: Vec<_> = members
            .iter()
            .map(|m| {
                let key = self.start_key(m);
                let n = self.starts.failures.get(&key).copied().unwrap_or(0);
                (key, n.saturating_add(1).max(spent))
            })
            .collect();
        let retain = kind != StartFailureKind::Opaque || counts.iter().any(|(_, n)| *n >= 2);
        let mut next = self.snapshot.clone();
        if retain {
            next.owe_queued(
                0..members.len(),
                crate::db::turns::TerminalOutcome::Failed,
                origin::now_ms(),
            );
            for (index, original) in members.iter().enumerate() {
                next.retained_inputs.push(RetainedInput {
                    input: InputAttempt {
                        identity: sources::identity(original),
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
                        reason: format!("{START_REJECTED}{detail}"),
                        start_failure: Some(StartFailureDetail {
                            kind,
                            failures: counts[index].1,
                        }),
                    },
                    disposition: Some(RetainedDisposition::KnownNotSent),
                    notice: NoticeIntent {
                        kind: "retained_retry_required".into(),
                        enqueued: false,
                    },
                });
            }
            for bind in &mut next.admission_binds {
                if let BindAt::Queued { index, .. } = &mut bind.at {
                    if *index < members.len() {
                        bind.at = BindAt::Opaque;
                    } else {
                        *index -= members.len();
                    }
                }
            }
            next.items.drain(..members.len());
            next.handoff_fronts_left();
            // A continuation refused before any key is retained, not retried: its barrier closes.
            let dropped = super::effort_continue::Dropped::Only(members);
            super::effort_continue::close_dropped(&mut next, dropped);
        }
        self.commit(next)?;
        for (key, n) in counts {
            self.starts.failures.insert(key, n);
        }
        self.starts.closing = pin;
        self.revoke_front();
        self.held = None;
        Ok(Some(retain))
    }
    #[cfg(unix)]
    pub fn start_cleanup_completed(&mut self, pin: &serde_json::Value) -> bool {
        if !self
            .starts
            .closing
            .as_ref()
            .is_some_and(|closing| closing == pin)
        {
            return false;
        }
        self.starts.closing = None;
        true
    }
    pub fn attemptless_notice_enqueued(&mut self, identity: QueueIdentity) -> Result<(), String> {
        if let Some(told) = self.front_refusal_told(&identity) {
            return told;
        }
        let mut next = self.snapshot.clone();
        let retained = next
            .retained_inputs
            .iter_mut()
            .find(|r| r.input.identity == identity && r.input.attempt.is_none())
            .ok_or("stale attemptless notice")?;
        retained.notice.enqueued = true;
        self.commit(next)
    }

    /// Why the ticket's original ended for good without a key: a never-attempted row under the
    /// caller's own context, or a refusal whose record is all that stays of a ticket without a bind.
    pub fn unsent_end(
        &self,
        ticket: &str,
        original: &PendingQueueItem,
        context: &serde_json::Value,
    ) -> Result<Option<String>, String> {
        let ticket = Ticket::new(ticket)?;
        if self.exact_turn(&ticket, original)? == source_admission::TurnBind::Absent {
            return Ok(None);
        }
        let (snapshot, receipt) = (&self.snapshot, ticket.receipt(original));
        let row = snapshot.retained_inputs.iter().find_map(|row| {
            let own = matches!(row.disposition, Some(RetainedDisposition::KnownNotSent))
                && (row.input.members()).any(|member| ticket.receipt(member) == receipt);
            row.attemptless_end().filter(|_| own)
        });
        if let Some(reason) = row {
            let saved = Self::context_in(snapshot, &receipt).and_then(|c| c.execution.as_ref());
            if saved != Some(context) {
                return Err("owner rejection context mismatch".into());
            }
            return Ok(Some(reason.into()));
        }
        if (snapshot.admission_binds.iter()).any(|bind| bind.receipt == receipt) {
            return Ok(None);
        }
        let member = refused::refused_member(original);
        let fronts = (snapshot.refused_fronts.iter()).map(|r| (&r.members, &r.reason));
        let inputs = (snapshot.refused_inputs.iter()).map(|r| (&r.members, &r.reason));
        let refused = fronts
            .chain(inputs)
            .find(|(unit, _)| unit.contains(&member));
        Ok(refused.map(|(_, reason)| reason.clone()))
    }
}

#[cfg(all(test, unix))]
#[path = "start_failure_tests.rs"]
mod tests;
