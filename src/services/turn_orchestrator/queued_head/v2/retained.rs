use super::*;
use crate::db::turns::TerminalOutcome;

#[derive(PartialEq, Eq)]
enum HeldWait {
    Ordinary,
    Readiness,
}
impl InputAttempt {
    pub(super) fn same_members(&self, originals: &[QueueIdentity]) -> bool {
        self.members()
            .map(sources::identity)
            .eq(originals.iter().cloned())
    }

    pub(super) fn has_native_intent(&self) -> bool {
        self.payload
            .as_ref()
            .is_some_and(|payload| payload.attribution.get("native_intent").is_some())
    }
}

impl SnapshotV2 {
    fn retain_unconfirmed(&mut self) -> Result<(), String> {
        let input = self
            .head_injection
            .take()
            .ok_or("active head disappeared")?;
        remove_members(self, &input)?;
        self.retained_inputs.push(RetainedInput {
            input,
            reason: RetainedReason::Unconfirmed,
            disposition: None,
            notice: NoticeIntent {
                kind: "unconfirmed".into(),
                enqueued: false,
            },
        });
        Ok(())
    }

    #[cfg(unix)]
    pub(crate) fn legacy_followers(&self, key: &AttemptRef) -> Option<Vec<QueueIdentity>> {
        let mut inputs = self
            .head_injection
            .iter()
            .chain(
                self.retained_inputs
                    .iter()
                    .filter(|r| {
                        matches!(r.reason, RetainedReason::Unconfirmed)
                            && (r.native_held() || r.disposition.is_none() && !r.notice.enqueued)
                    })
                    .map(|r| &r.input),
            )
            .filter(|input| input.has_native_intent() && key.matches(input));
        let mut terminals = self.closed.terminals().filter(|t| {
            t.identity == key.identity || t.native_attempt.as_ref() == Some(&key.attempt.nonce)
        });
        if let Some(input) = inputs.next() {
            return (inputs.next().is_none() && terminals.next().is_none())
                .then(|| input.members().skip(1).map(sources::identity).collect());
        }
        let terminal = terminals.next()?;
        (terminal.identity == key.identity
            && terminal
                .native_attempt
                .as_ref()
                .is_none_or(|n| n == &key.attempt.nonce)
            && terminals.next().is_none())
        .then(Vec::new)
    }
}

impl Owner {
    #[cfg(unix)]
    pub(crate) fn adopt_legacy(&mut self, adopted: Option<&AttemptRef>) -> Result<(), String> {
        let mut next = self.snapshot.clone();
        next.source_bindings.clear();
        if next
            .head_injection
            .as_ref()
            .is_some_and(|head| head.phase != HeadPhase::Reserved && head.has_native_intent())
        {
            next.retain_unconfirmed()?;
        }
        if let Some(key) = adopted {
            if let Some(held) = next
                .retained_inputs
                .iter_mut()
                .find(|held| key.matches(&held.input))
            {
                held.disposition = Some(RetainedDisposition::NativeHeld);
                held.notice.kind.clear();
            } else {
                let terminal = next
                    .closed
                    .terminals_mut()
                    .find(|t| t.identity == key.identity)
                    .ok_or("legacy terminal missing")?;
                terminal.native_attempt = Some(key.attempt.nonce.clone());
            }
        }
        self.commit(next)
    }

    /// Positive no-content ends this attempt; the original keeps its queue slot and receipt.
    /// Only the distinct successor may acquire a new effect permit.
    #[cfg(any(test, feature = "test-support"))]
    pub fn successor_not_sent(
        &mut self,
        key: &AttemptRef,
        proof: crate::services::claude_tui::owner_input::NotSentProof,
        nonce: String,
    ) -> Result<AttemptRef, String> {
        proof.into_reason(&serde_json::to_value(key).map_err(|e| e.to_string())?)?;
        if nonce.is_empty() || nonce == key.attempt.nonce {
            return Err("successor needs a distinct nonce".into());
        }
        let mut next = self.snapshot.clone();
        let head = next.head_injection.as_mut().ok_or("no live head")?;
        if !key.matches(head) || !super::front_holds(&next.items, head) {
            return Err("stale no-content successor".into());
        }
        let mut successor = key.clone();
        successor.attempt.nonce = nonce;
        head.attempt = Some(successor.attempt.clone());
        head.phase = HeadPhase::Reserved;
        head.confirmation_deadline_ms = None;
        head.payload_window = None;
        head.resolved_source = None;
        head.resolved_target = None;
        head.preparation_hold = None;
        // Every member keeps its ticket and moves to the successor together.
        for bind in &mut next.admission_binds {
            if let BindAt::Attempt { attempt, .. } = &mut bind.at
                && *attempt == key.attempt
            {
                *attempt = successor.attempt.clone();
            }
        }
        self.commit(next)?;
        Ok(successor)
    }

    /// When `tick` next settles: the head's retention, the front's readiness or retry due, or the
    /// held original's next delay notice.
    pub fn settle_due(&self) -> Option<u64> {
        let notice = self.hold_notice_due();
        [self.deadline_due(), notice].into_iter().flatten().min()
    }

    /// `settle_due` without the delay notices, for a drive that has no notice sender.
    pub fn deadline_due(&self) -> Option<u64> {
        let front = self.front_due();
        let front = [front, self.retry_due()].into_iter().flatten().min();
        self.head_due().or(front)
    }

    /// When `tick` next retains the head: its confirmation deadline, at once (0) for a head it
    /// retains without one, `None` while the head is reserved, bootstrapping or absent.
    fn head_due(&self) -> Option<u64> {
        let head = self.snapshot.head_injection.as_ref()?;
        if head.phase == HeadPhase::Reserved || head.has_native_intent() {
            return None;
        }
        let bootstrapping = matches!(head.payload_window, Some(PayloadWindow::Bootstrap));
        match head.confirmation_deadline_ms {
            Some(deadline) => Some(deadline),
            None => (head.phase == HeadPhase::Unknown || !bootstrapping).then_some(0),
        }
    }

    pub fn tick(&mut self, now: u64) -> Result<(), String> {
        self.tick_at(now, false)
    }

    /// The boot recovery's tick leaves uncapped holds for the drive's first pane read.
    pub fn boot_tick(&mut self, now: u64) -> Result<(), String> {
        self.remember_boot_holds(now);
        self.tick_at(now, true)
    }

    fn tick_at(&mut self, now: u64, boot: bool) -> Result<(), String> {
        self.refuse_expired_front(now, boot)?;
        let mut next = self.snapshot.clone();
        next.consume_retry_due(now);
        if self.head_due().is_some_and(|due| now >= due) {
            next.retain_unconfirmed()?;
        }
        super::migration::anchor_terminals(&mut next, now);
        super::source_admission::expire_binds(&mut next, now);
        next.closed.expire(now);
        self.commit(next)?;
        self.project_slots();
        Ok(())
    }

    pub fn settle(&mut self, key: &AttemptRef, delivered: bool, now: u64) -> Result<(), String> {
        self.settle_inner(key, delivered, now, None)
    }

    pub fn retain_native_custody(
        &mut self,
        key: &AttemptRef,
        originals: &[QueueIdentity],
    ) -> Result<(), String> {
        self.recover()?;
        if originals.first() != Some(&key.identity) || key.attempt.nonce.is_empty() {
            return Err("native custody original identity changed".into());
        }
        if let Some(entry) = self
            .snapshot
            .retained_inputs
            .iter()
            .find(|entry| key.matches(&entry.input))
        {
            return (entry.native_held() && entry.input.same_members(originals))
                .then_some(())
                .ok_or_else(|| "native retained originals changed".into());
        }
        if self.native_receipts_match(key, originals)? {
            return Ok(());
        }
        let mut next = self.snapshot.clone();
        let input = next
            .head_injection
            .take()
            .filter(|input| {
                key.matches(input)
                    && input.phase != HeadPhase::Reserved
                    && input.same_members(originals)
            })
            .ok_or("native held head or originals changed")?;
        remove_members(&mut next, &input)?;
        next.retained_inputs.push(RetainedInput {
            input,
            reason: RetainedReason::Unconfirmed,
            disposition: Some(RetainedDisposition::NativeHeld),
            notice: NoticeIntent {
                kind: String::new(),
                enqueued: false,
            },
        });
        self.commit(next)?;
        self.revoke_front();
        Ok(())
    }

    pub(crate) fn reconcile_restart_keyed_notices(
        &mut self,
        groups: &std::collections::BTreeMap<String, (AttemptRef, Vec<QueueIdentity>)>,
    ) -> Result<(), String> {
        self.recover()?;
        let mut next = None;
        for (index, entry) in self.snapshot.retained_inputs.iter().enumerate() {
            if !entry.native_held() || entry.notice.enqueued {
                continue;
            }
            let owed = !entry.input.original.author_is_bot
                && crate::services::tui_input::input_key::is_real_discord_message_id_value(
                    entry.input.original.message_id,
                )
                && entry
                    .input
                    .attempt
                    .as_ref()
                    .and_then(|attempt| groups.get(&attempt.nonce))
                    .is_some_and(|(key, originals)| {
                        key.matches(&entry.input) && entry.input.same_members(originals)
                    });
            let kind = if owed { RESTART_KEYED_NOTICE } else { "" };
            if kind != entry.notice.kind {
                next.get_or_insert_with(|| self.snapshot.clone())
                    .retained_inputs[index]
                    .notice
                    .kind = kind.into();
            }
        }
        match next {
            Some(next) => self.commit(next),
            None => Ok(()),
        }
    }

    pub fn owes_restart_notice(&self) -> bool {
        self.snapshot.retained_inputs.iter().any(|entry| {
            entry.native_held()
                && !entry.notice.enqueued
                && entry.notice.kind == RESTART_KEYED_NOTICE
        })
    }

    pub fn restart_notice_enqueued(&mut self, key: &AttemptRef) -> Result<(), String> {
        if self.snapshot.retained_inputs.iter().any(|entry| {
            key.matches(&entry.input)
                && entry.native_held()
                && entry.notice.kind == RESTART_KEYED_NOTICE
        }) {
            self.notice_enqueued(key)
        } else {
            Ok(())
        }
    }

    pub fn settle_native(
        &mut self,
        key: &AttemptRef,
        expected: &[QueueIdentity],
        now: u64,
    ) -> Result<(), String> {
        self.recover()?;
        if expected.first() != Some(&key.identity) || key.attempt.nonce.trim().is_empty() {
            return Err("native completion original identity changed".into());
        }
        if self.settled_native(key, expected)? {
            return Ok(());
        }
        self.settle_inner(key, true, now, Some(expected))
    }

    #[cfg(unix)]
    pub fn confirms_native_release(
        &mut self,
        namespace: &str,
        key: &AttemptRef,
        expected: &[QueueIdentity],
    ) -> Result<bool, String> {
        self.recover()?;
        if self.snapshot.namespace.as_deref() != Some(namespace) {
            return Err("native completion release namespace changed".into());
        }
        self.settled_native(key, expected)
    }

    fn native_receipts_match(
        &self,
        key: &AttemptRef,
        expected: &[QueueIdentity],
    ) -> Result<bool, String> {
        let mut receipts = self
            .snapshot
            .closed
            .terminals()
            .filter(|terminal| terminal.native_attempt.as_deref() == Some(&key.attempt.nonce))
            .map(|terminal| &terminal.identity)
            .peekable();
        if receipts.peek().is_none() {
            return Ok(false);
        }
        if expected.first() != Some(&key.identity) || !receipts.eq(expected) {
            return Err("native completion durable original cohort changed".into());
        }
        Ok(true)
    }

    fn settled_native(&self, key: &AttemptRef, expected: &[QueueIdentity]) -> Result<bool, String> {
        if !self.native_receipts_match(key, expected)? {
            return Ok(false);
        }
        if self
            .snapshot
            .head_injection
            .iter()
            .chain(
                self.snapshot
                    .retained_inputs
                    .iter()
                    .map(|entry| &entry.input),
            )
            .any(|input| key.matches(input))
        {
            return Err("native completion durable original cohort changed".into());
        }
        Ok(true)
    }

    pub fn ack_native_terminal(
        &mut self,
        key: &AttemptRef,
        expected: &[QueueIdentity],
    ) -> Result<(), String> {
        self.recover()?;
        if !self.native_receipts_match(key, expected)? {
            return Ok(());
        }
        let mut next = self.snapshot.clone();
        for terminal in next
            .closed
            .terminals_mut()
            .filter(|terminal| terminal.native_attempt.as_deref() == Some(&key.attempt.nonce))
        {
            terminal.native_attempt = None;
        }
        self.commit(next)
    }

    fn settle_inner(
        &mut self,
        key: &AttemptRef,
        delivered: bool,
        now: u64,
        native: Option<&[QueueIdentity]>,
    ) -> Result<(), String> {
        let mut next = self.snapshot.clone();
        let active = next
            .head_injection
            .as_ref()
            .is_some_and(|head| key.matches(head));
        let retained = next
            .retained_inputs
            .iter()
            .position(|entry| key.matches(&entry.input));
        if active
            && next
                .head_injection
                .as_ref()
                .is_some_and(|head| head.phase == HeadPhase::Reserved)
        {
            return Err("effect not armed".into());
        }
        if !active && retained.is_none() {
            return Err("stale exact attempt".into());
        }
        if delivered {
            super::source_admission::settle_binds(&mut next, key, now);
            let mut members = Vec::new();
            if active && let Some(input) = next.head_injection.take() {
                remove_members(&mut next, &input)?;
                members.extend(input.members().map(sources::identity));
            }
            if let Some(at) = retained {
                let entry = next.retained_inputs.remove(at);
                members.extend(entry.input.members().map(sources::identity));
            }
            if native.is_some_and(|expected| expected != members.as_slice()) {
                return Err("native completion original cohort changed".into());
            }
            next.deliver_hold_notices(&members);
            // A local submit settles the whole unit in this one transition.
            for identity in members {
                next.closed.0.push(ClosedEntry::Terminal(TerminalIdentity {
                    identity,
                    settled_at_ms: now,
                    native_attempt: native.map(|_| key.attempt.nonce.clone()),
                }));
            }
        } else if active {
            next.head_injection
                .as_mut()
                .ok_or("active head disappeared")?
                .phase = HeadPhase::Unknown;
        }
        // Only this transition's own candidate may warm the session when it lands.
        self.warming = delivered && self.pending.is_none();
        let committed = self.commit(next);
        if self.pending.is_none() {
            self.warming = false;
        }
        committed?;
        self.project_slots();
        Ok(())
    }

    /// A refusal before any key that a later look may clear: the attempt ends unretained and the
    /// original keeps its queue slot and ticket for the next wake.
    pub fn hold_not_sent(
        &mut self,
        key: &AttemptRef,
        proof: crate::services::claude_tui::owner_input::NotSentProof,
    ) -> Result<(), String> {
        self.hold_not_sent_with_due(key, proof, 0, HeldWait::Ordinary)
    }

    /// The exact leaf proved no key; leave its original and first readiness due in one commit.
    pub fn hold_readiness_not_sent(
        &mut self,
        key: &AttemptRef,
        proof: crate::services::claude_tui::owner_input::NotSentProof,
        now: u64,
    ) -> Result<(), String> {
        self.hold_not_sent_with_due(key, proof, now, HeldWait::Readiness)
    }

    fn hold_not_sent_with_due(
        &mut self,
        key: &AttemptRef,
        proof: crate::services::claude_tui::owner_input::NotSentProof,
        now: u64,
        wait: HeldWait,
    ) -> Result<(), String> {
        let pre_key_hold = super::readiness_hold::uncapped_channel(proof.channel());
        if self.routine_delivery_closed(key) {
            return self.refuse_not_sent(key, proof);
        }
        proof.into_reason(&serde_json::to_value(key).map_err(|e| e.to_string())?)?;
        let mut next = self.snapshot.clone();
        let head = next
            .head_injection
            .take_if(|head| key.matches(head))
            .ok_or("stale held attempt")?;
        let message = head.original.message_id;
        if wait == HeldWait::Readiness {
            use crate::services::claude_tui::input::PreparationHold;
            next.remember_readiness_hold(
                head.members(),
                PreparationHold::IDLE_EVIDENCE_PENDING,
                now,
            )?;
        }
        if pre_key_hold
            && head
                .payload
                .as_ref()
                .is_none_or(|payload| payload.attribution.get("native_intent").is_none())
        {
            next.remember_unkeyed_attempt(key);
        }
        if pre_key_hold && wait == HeldWait::Ordinary {
            next.end_episode(&refused::refused_member(&head.original));
            self.granted = None;
        }
        let attempt = &key.attempt;
        next.drop_attempt_binds(attempt);
        self.commit(next)?;
        self.held = Some(message);
        // A proven-unsent paste can never be observed, so its ledger entry is forgotten.
        let (provider, owner) = (&attempt.provider, &attempt.target.owner);
        crate::services::tui_prompt_dedupe::withdraw_injected_steer(
            provider,
            owner,
            &attempt.nonce,
        );
        Ok(())
    }

    pub fn retain_not_sent(
        &mut self,
        key: &AttemptRef,
        proof: crate::services::claude_tui::owner_input::NotSentProof,
    ) -> Result<(), String> {
        if self.routine_delivery_closed(key) {
            return self.refuse_not_sent(key, proof);
        }
        let reason = proof.into_reason(&serde_json::to_value(key).map_err(|e| e.to_string())?)?;
        self.retain_known_not_sent(key, reason)
    }

    fn without_head(&self) -> Result<(SnapshotV2, InputAttempt), String> {
        let mut next = self.snapshot.clone();
        let released = (next.head_injection.take()).ok_or("pre-key reservation missing")?;
        if !super::front_holds(&next.items, &released) {
            return Err("pre-key reservation no longer holds its input".into());
        }
        next.rebind_queued(&released);
        Ok((next, released))
    }

    fn reserves(&self, key: &AttemptRef) -> bool {
        (self.snapshot.head_injection.as_ref())
            .is_some_and(|head| head.phase == HeadPhase::Reserved && key.matches(head))
    }

    pub fn release_reserved(&mut self, key: &AttemptRef) -> Result<bool, String> {
        self.recover()?;
        if !self.reserves(key) {
            return Ok(false);
        }
        let (next, _) = self.without_head()?;
        self.commit(next)?;
        Ok(true)
    }

    pub fn release_unconfirmed(&mut self, nonce: &str) -> Result<(), String> {
        let head = (self.pending.as_ref()).and_then(|(_, next)| next.head_injection.as_ref());
        let Some(key) = head.and_then(|head| {
            let attempt = head.attempt.clone().filter(|a| a.nonce == nonce)?;
            Some(AttemptRef {
                identity: head.identity.clone(),
                attempt,
            })
        }) else {
            return Ok(());
        };
        (self.release_reserved(&key))
            .or_else(|_| self.release_reserved(&key))
            .map(drop)
    }

    #[cfg(unix)]
    pub(crate) fn retain_settled(
        &mut self,
        key: &AttemptRef,
        refused: &[(u64, String)],
        now: u64,
    ) -> Result<(), String> {
        self.recover()?;
        if !self.reserves(key) {
            return Err("stale settled reservation".into());
        }
        let (mut next, unit) = self.without_head()?;
        let members: Vec<PendingQueueItem> = unit.members().cloned().collect();
        let mut dropped = Vec::new();
        for (index, item) in members.iter().enumerate().rev() {
            let ids = (sources::identity(item).sources.into_iter()).map(|s| s.message_id);
            let (gone, kept): (Vec<u64>, Vec<u64>) =
                ids.partition(|id| refused.iter().any(|(refused, _)| refused == id));
            let Some((_, reason)) = refused.iter().find(|(id, _)| gone.contains(id)) else {
                continue;
            };
            next.owe_queued([index], TerminalOutcome::Failed, now);
            let split = source_admission::without_sources(item, &gone)
                .zip(source_admission::without_sources(item, &kept));
            let (rest, ended) = match split {
                Some((rest, ended)) => (Some(rest), RetainedInput::prior_delivery(&ended, reason)),
                None if kept.is_empty() => (None, RetainedInput::prior_delivery(item, reason)),
                None => (None, RetainedInput::opaque_unsent(item)),
            };
            next.replace_queued(index, rest);
            next.retained_inputs.retain(|old| {
                old.input.attempt.is_some()
                    || !source_admission::same_original(&old.input.original, &ended.input.original)
            });
            next.retained_inputs.push(ended);
            dropped.push(item.clone());
        }
        super::effort_continue::close_dropped(
            &mut next,
            super::effort_continue::Dropped::Only(&dropped),
        );
        for item in &dropped {
            next.handoff_input_left(&sources::identity(item));
        }
        self.commit(next)?;
        self.revoke_front();
        Ok(())
    }

    #[cfg(unix)]
    pub(crate) fn recover_native_no_key(
        &mut self,
        key: &AttemptRef,
        expected: &[QueueIdentity],
        ticket: &crate::services::tui_input::human_frame::history::v2::native::Ticket,
        reason: Option<String>,
    ) -> Result<(), String> {
        self.recover()?;
        if expected.first() != Some(&key.identity)
            || ticket.key != serde_json::to_value(key).map_err(|e| e.to_string())?
        {
            return Err("native no-key recovery identity changed".into());
        }
        if let Some(head) = self
            .snapshot
            .head_injection
            .as_ref()
            .filter(|head| key.matches(head))
        {
            if head.original.channel_id != Some(ticket.channel_id) || !head.same_members(expected) {
                return Err("native no-key recovery original cohort changed".into());
            }
            if let Some(reason) = reason {
                self.retain_known_not_sent(key, reason)?;
            } else {
                let (next, _) = self.without_head()?;
                self.commit(next)?;
            }
        } else {
            let queued = expected.iter().all(|identity| {
                self.snapshot.items.iter().any(|item| {
                    item.channel_id == Some(ticket.channel_id)
                        && sources::identity(item) == *identity
                })
            });
            let retained = self.snapshot.retained_inputs.iter().any(|entry| {
                key.matches(&entry.input)
                    && entry.input.original.channel_id == Some(ticket.channel_id)
                    && matches!(entry.disposition, Some(RetainedDisposition::KnownNotSent))
                    && entry.input.same_members(expected)
            });
            let refused = self.snapshot.closed.refusals().any(|entry| {
                entry.input.matches(key)
                    && entry
                        .members
                        .iter()
                        .map(|member| &member.identity)
                        .eq(expected)
            });
            if !(queued || retained || refused) {
                return Err("native no-key original custody unresolved".into());
            }
        }
        self.ack_source(ticket, None)
    }

    fn retain_known_not_sent(&mut self, key: &AttemptRef, reason: String) -> Result<(), String> {
        let mut next = self.snapshot.clone();
        if !next.head_injection.as_ref().is_some_and(|h| key.matches(h)) {
            return Err("stale NotSent attempt".into());
        }
        let mut input = next.head_injection.take().ok_or("missing NotSent input")?;
        remove_members(&mut next, &input)?;
        input.phase = HeadPhase::Reserved;
        // No later look submits a permanent refusal, so its origin's execution has failed.
        let permanent = permanent_no_key(&reason) && {
            use adk_failure_policy::{Disposition, Failure, resolve};
            resolve(Failure::IsolatedItem, |alarm| {
                tracing::warn!(
                    channel_id = ?input.original.channel_id,
                    message_id = input.original.message_id,
                    ?alarm,
                    "input was proved not sent and will not be retried"
                )
            }) == Disposition::SkipAndWarn
        };
        let reason = format!("known_not_sent: {reason}");
        if permanent {
            let now = super::origin::now_ms();
            next.owe_attempt_with_reason(&input, TerminalOutcome::Failed, now, Some(&reason));
        }
        let members: Vec<PendingQueueItem> = input.members().cloned().collect();
        next.retained_inputs.push(RetainedInput {
            input,
            reason: RetainedReason::Rejected {
                reason,
                start_failure: None,
            },
            disposition: Some(RetainedDisposition::KnownNotSent),
            notice: NoticeIntent {
                kind: "retained_retry_required".into(),
                enqueued: false,
            },
        });
        if permanent {
            let dropped = super::effort_continue::Dropped::Only(&members);
            super::effort_continue::close_dropped(&mut next, dropped);
        }
        self.commit(next)?;
        self.project_slots();
        Ok(())
    }
    pub(crate) fn project_slots(&self) {
        #[cfg(any(test, feature = "test-support"))]
        if self.fault == Fault::BeforeProjection {
            return;
        }
        for entry in &self.snapshot.retained_inputs {
            let Some(attempt) = &entry.input.attempt else {
                continue;
            };
            let (provider, owner) = (&attempt.provider, &attempt.target.owner);
            // A proven-unsent paste can never be observed, so its ledger entry is forgotten.
            if matches!(entry.disposition, Some(RetainedDisposition::KnownNotSent)) {
                crate::services::tui_prompt_dedupe::withdraw_injected_steer(
                    provider,
                    owner,
                    &attempt.nonce,
                );
            } else {
                crate::services::tui_prompt_dedupe::retain_injected_steer(
                    provider,
                    owner,
                    &attempt.nonce,
                );
            }
        }
    }

    pub fn notice_enqueued(&mut self, key: &AttemptRef) -> Result<(), String> {
        if let Some(told) = self.refusal_told(&key.identity, Some(&key.attempt)) {
            return told;
        }
        let mut next = self.snapshot.clone();
        let entry = next
            .retained_inputs
            .iter_mut()
            .find(|entry| key.matches(&entry.input))
            .ok_or("stale notice attempt")?;
        if entry.notice.enqueued {
            return Ok(());
        }
        entry.notice.enqueued = true;
        // A told retryable proven-unsent input is never resubmitted; a permanent one owed at retain.
        let known = matches!(entry.disposition, Some(RetainedDisposition::KnownNotSent));
        let input = entry.input.clone();
        if known && !permanently_refused(entry) {
            let reason = match &entry.reason {
                RetainedReason::Rejected { reason, .. } => Some(reason.clone()),
                _ => None,
            };
            let now = super::origin::now_ms();
            next.owe_attempt_with_reason(&input, TerminalOutcome::Failed, now, reason.as_deref());
        }
        if known {
            // A told proven-unsent continuation is never resubmitted either: its barrier closes.
            let members: Vec<PendingQueueItem> = input.members().cloned().collect();
            let dropped = super::effort_continue::Dropped::Only(&members);
            super::effort_continue::close_dropped(&mut next, dropped);
        }
        self.commit(next)
    }
}

impl RetainedInput {
    pub(crate) fn native_held(&self) -> bool {
        matches!(&self.disposition, Some(RetainedDisposition::NativeHeld))
    }

    pub(crate) fn owed_to_owner(&self) -> bool {
        !(self.notice.enqueued
            && (matches!(
                (&self.disposition, self.notice.kind.as_str()),
                (
                    Some(RetainedDisposition::KnownNotSent | RetainedDisposition::OpaqueUnsent),
                    "retained_retry_required"
                ) | (
                    None | Some(RetainedDisposition::KnownNotSent),
                    "unconfirmed"
                )
            ) || (self.notice.is_cleared() && !self.native_held())))
    }

    /// Whether this retention still holds `message`'s intake custody: the owner owes it and no
    /// clear has answered it, so a later delivery or retry may still follow.
    pub fn holds_custody(&self, message: u64) -> bool {
        self.owed_to_owner()
            && !self.notice.is_cleared()
            && self.input.members().any(|item| {
                item.message_id == message || item.source_message_ids.contains(&message)
            })
    }

    /// Whether this unowed retention closes an attempt bind: one of its attempt naming the input or
    /// any member it carried, matched member by member as a delivered settle would settle it.
    pub(crate) fn closes_bind(&self, identity: &QueueIdentity, attempt: &AttemptIdentity) -> bool {
        !self.owed_to_owner()
            && self.input.attempt.as_ref() == Some(attempt)
            && (self.input.identity == *identity
                || (self.input.members()).any(|member| sources::identity(member) == *identity))
    }
}

/// Refusals that no later look can turn into a submit; their originals stay retained.
pub fn permanent_no_key(reason: &str) -> bool {
    matches!(
        reason,
        "vetoed: frame_mismatch" | "vetoed: InvalidInput" | "vetoed: cold pane identity mismatch"
    ) || reason.starts_with("vetoed: invalid_prompt:")
}

/// Whether the owner refused a retained input for a reason no later look clears.
pub(super) fn permanently_refused(entry: &RetainedInput) -> bool {
    matches!(&entry.reason, RetainedReason::Rejected { reason, .. }
        if reason.strip_prefix("known_not_sent: ").is_some_and(permanent_no_key))
}

/// Whether a retained input was refused before any key for a reason a later look may clear. One
/// whose resend ask already went out stays retained: resending it is now the person's choice.
pub(super) fn requeueable(entry: &RetainedInput, terminal: &Closed) -> bool {
    let RetainedReason::Rejected { reason, .. } = &entry.reason else {
        return false;
    };
    let refused = reason.strip_prefix("known_not_sent: ");
    !entry.notice.enqueued
        && matches!(entry.disposition, Some(RetainedDisposition::KnownNotSent))
        && entry.input.phase == HeadPhase::Reserved
        && entry.input.attempt.is_some()
        && refused.is_some_and(|refused| !permanent_no_key(refused))
        && !(entry.input.members().map(sources::identity))
            .any(|member| terminal.terminals().any(|t| t.identity == member))
}

impl SnapshotV2 {
    /// Puts each proven-unsent retained input `pick` names back in the queue, original then
    /// followers, behind any attempted head; its unsent notice leaves with the entry.
    pub(super) fn requeue_known_not_sent(
        &mut self,
        pick: impl Fn(&RetainedInput) -> bool,
    ) -> Vec<RetainedInput> {
        let at = self
            .head_injection
            .as_ref()
            .map_or(0, |head| head.members().count());
        let mut moved = Vec::new();
        let mut index = 0;
        while index < self.retained_inputs.len() {
            let entry = &self.retained_inputs[index];
            let slot = at + moved.iter().map(|(_, n)| n).sum::<usize>();
            let members: Vec<PendingQueueItem> = entry.input.members().cloned().collect();
            let found = |m: &PendingQueueItem| {
                let id = sources::identity(m);
                let at = self
                    .items
                    .iter()
                    .position(|item| sources::identity(item) == id);
                at.map(|at| (at, &self.items[at]))
            };
            // A member the head or an earlier requeue holds, or queued under another body, is a
            // conflict this cannot settle; an equal untried copy merges into its slot.
            let conflict = members.iter().any(|m| {
                found(m).is_some_and(|(at, q)| at < slot || !source_admission::same_original(q, m))
            });
            if !pick(entry) || !requeueable(entry, &self.closed) || conflict {
                index += 1;
                continue;
            }
            let entry = self.retained_inputs.remove(index);
            let mut tail = self.items.split_off(slot);
            for member in &members {
                let id = sources::identity(member);
                match tail.iter().position(|item| sources::identity(item) == id) {
                    Some(copy) => self.items.push(tail.remove(copy)),
                    None => self.items.push(member.clone()),
                }
            }
            self.items.append(&mut tail);
            self.rebind_queued(&entry.input);
            moved.push((entry, members.len()));
        }
        moved.into_iter().map(|(entry, _)| entry).collect()
    }
}

impl SnapshotV2 {
    /// Keeps the retained original and transfers its copy's ticket to that exact attempt.
    fn isolate_retained_copies(&mut self, from: usize, pre_key_hold: bool) -> bool {
        let retained: Vec<(PendingQueueItem, Option<AttemptIdentity>)> = self
            .retained_inputs
            .iter()
            .filter(|entry| {
                if pre_key_hold {
                    entry.notice.enqueued
                        || matches!(entry.disposition, Some(RetainedDisposition::KnownNotSent))
                } else {
                    entry.notice.enqueued && entry.input.attempt.is_some()
                }
            })
            .flat_map(|entry| {
                entry
                    .input
                    .members()
                    .cloned()
                    .map(move |item| (item, entry.input.attempt.clone()))
            })
            .collect();
        let (mut at, before) = (from, self.items.len());
        while at < self.items.len() {
            let item = &self.items[at];
            let Some((_, attempt)) = retained
                .iter()
                .find(|(m, _)| source_admission::same_original(item, m))
            else {
                at += 1;
                continue;
            };
            if let Some(attempt) = attempt {
                let identity = sources::identity(item);
                for mut bind in self.items[at].entry.binds.drain(..) {
                    bind.at = BindAt::Attempt {
                        identity: identity.clone(),
                        attempt: attempt.clone(),
                    };
                    self.admission_binds.push(bind);
                }
            }
            self.items.remove(at);
        }
        self.items.len() != before
    }
}

impl Owner {
    /// Reconciles old retained inputs and queued copies under the boot policy in one commit.
    pub fn recover_retained_inputs(
        &mut self,
        pre_key_hold: bool,
    ) -> Result<Vec<RetainedInput>, String> {
        let mut next = self.snapshot.clone();
        let from = (next.head_injection.as_ref()).map_or(0, |head| head.members().count());
        let isolated = next.isolate_retained_copies(from, pre_key_hold);
        let moved = if pre_key_hold {
            Vec::new()
        } else {
            next.requeue_known_not_sent(|_| true)
        };
        if moved.is_empty() && !isolated {
            return Ok(moved);
        }
        if next.head_injection.is_none() {
            self.revoke_front();
        }
        self.commit(next)?;
        self.project_slots();
        Ok(moved)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn requeue_known_not_sent(&mut self) -> Result<Vec<RetainedInput>, String> {
        self.recover_retained_inputs(false)
    }
}

/// Removes every member of `input` from the queue front in one snapshot; the tail keeps its
/// originals and tickets and only moves up.
pub(super) fn remove_members(
    snapshot: &mut SnapshotV2,
    input: &InputAttempt,
) -> Result<(), String> {
    if !super::front_holds(&snapshot.items, input) {
        return Err("queue first item differs from selected head".into());
    }
    for _ in input.members() {
        snapshot.items.remove(0);
    }
    Ok(())
}
