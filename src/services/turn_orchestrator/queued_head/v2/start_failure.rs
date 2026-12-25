use super::*;

const PRIOR_DELIVERY: &str = "prior_delivery: ";

impl RetainedInput {
    pub(super) fn unattempted(
        original: &PendingQueueItem,
        reason: String,
        start_failure: Option<StartFailureDetail>,
        enqueued: bool,
    ) -> Self {
        let mut original = original.clone();
        original.entry = Default::default();
        Self {
            input: InputAttempt {
                identity: sources::identity(&original),
                original,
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
                reason,
                start_failure,
            },
            disposition: Some(RetainedDisposition::KnownNotSent),
            notice: NoticeIntent {
                kind: "retained_retry_required".into(),
                enqueued,
            },
        }
    }

    pub(super) fn opaque_unsent(original: &PendingQueueItem) -> Self {
        Self {
            disposition: Some(RetainedDisposition::OpaqueUnsent),
            ..Self::unattempted(original, "opaque_unsent".into(), None, false)
        }
    }

    pub(super) fn prior_delivery(original: &PendingQueueItem, refusal: &str) -> Self {
        let reason = format!("{PRIOR_DELIVERY}{refusal}");
        let mut kept = Self::unattempted(original, reason, None, false);
        kept.notice.kind = "unconfirmed".into();
        kept
    }

    pub(super) fn delivery_unknown(&self) -> bool {
        match &self.reason {
            RetainedReason::Unconfirmed => true,
            RetainedReason::Rejected { reason, .. } => reason.starts_with(PRIOR_DELIVERY),
        }
    }
}

impl Owner {
    pub(super) fn retry_member(front: &PendingQueueItem, member: &PendingQueueItem) -> bool {
        front.entry.start_failures == 0 || member.entry.start_failures > 0
    }
    #[cfg(unix)]
    pub fn retain_claimed_unconfirmed(
        &mut self,
        (front, number): (&Front, u64),
        reason: &str,
    ) -> Result<(), BeforeEffect> {
        if !self.owns_claim(front, number) {
            return Err(BeforeEffect::FrontChanged);
        }
        let mut next = self.snapshot.clone();
        let kept = RetainedInput::prior_delivery(&next.items[0], reason);
        next.owe_queued_with_reason(
            0..1,
            crate::db::turns::TerminalOutcome::Failed,
            origin::now_ms(),
            Some(reason),
        );
        next.retained_inputs.push(kept);
        next.retain_unattempted(1);
        self.commit(next)?;
        self.revoke_front();
        Ok(())
    }

    #[cfg(unix)]
    pub fn start_failed(
        &mut self,
        front: &Front,
        number: u64,
        members: &[PendingQueueItem],
        kind: StartFailureKind,
        detail: &str,
    ) -> Result<Option<bool>, String> {
        if self.pending.is_some() {
            return Err("start failure commit requires recovery".into());
        }
        if !self.owns_claim(front, number) {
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
        let mut next = self.snapshot.clone();
        let mut retain = kind != StartFailureKind::Opaque;
        for item in &mut next.items[..members.len()] {
            let count = &mut item.entry.start_failures;
            *count = count.saturating_add(1);
            retain |= *count >= 2;
        }
        if retain {
            let reason = format!("start_rejected: {detail}");
            next.owe_queued_with_reason(
                0..members.len(),
                crate::db::turns::TerminalOutcome::Failed,
                origin::now_ms(),
                Some(&reason),
            );
            for (index, original) in members.iter().enumerate() {
                next.retained_inputs.push(RetainedInput::unattempted(
                    original,
                    reason.clone(),
                    Some(StartFailureDetail {
                        kind,
                        failures: next.items[index].entry.start_failures,
                    }),
                    false,
                ));
            }
            next.retain_unattempted(members.len());
            // A continuation refused before any key is retained, not retried: its barrier closes.
            let dropped = super::effort_continue::Dropped::Only(members);
            super::effort_continue::close_dropped(&mut next, dropped);
        }
        self.commit(next)?;
        self.revoke_front();
        self.held = None;
        Ok(Some(retain))
    }
    pub fn attemptless_notice_enqueued(&mut self, identity: QueueIdentity) -> Result<(), String> {
        let mut next = self.snapshot.clone();
        let kept = (next.retained_inputs.iter_mut())
            .filter(|r| r.input.identity == identity && r.input.attempt.is_none())
            .min_by_key(|r| r.notice.enqueued);
        let known = kept.is_some();
        if let Some(retained) = kept.filter(|r| !r.notice.enqueued) {
            retained.notice.enqueued = true;
            return self.commit(next);
        }
        let told = self.refusal_told(&identity, None);
        told.unwrap_or_else(|| known.then_some(()).ok_or("stale attemptless notice".into()))
    }
}

#[cfg(all(test, unix))]
#[path = "start_failure_tests.rs"]
mod tests;
