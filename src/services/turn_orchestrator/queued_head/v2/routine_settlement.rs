//! Settles a routine's exact admission at the delivery deadline or on lease recovery.
use super::{source_admission as admission, *};
use crate::db::turns::TerminalOutcome;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Disposition {
    Withdrawn,
    Unconfirmed,
    Submitted,
    Rejected(String),
}

impl Owner {
    pub(super) fn routine_context(&self, key: &AttemptRef) -> Option<&Value> {
        self.snapshot.admission_binds.iter().find_map(|bind| {
            let BindAt::Attempt { identity, attempt } = &bind.at else {
                return None;
            };
            let context = bind.context.as_ref()?.execution.as_ref()?;
            (*identity == key.identity && *attempt == key.attempt && context["origin"] == "routine")
                .then_some(context)
        })
    }

    /// Commits the approval before the leaf can send a key, so recovery can distinguish a
    /// previously approved writer from a bootstrap that never received permission.
    pub(super) fn approve_routine_first_key(
        &mut self,
        key: &AttemptRef,
        now: &dyn Fn() -> u64,
    ) -> Result<(), String> {
        let head = self
            .snapshot
            .head_injection
            .as_ref()
            .filter(|head| key.matches(head))
            .ok_or("stale first key attempt")?;
        if head.routine_delivery != Some(RoutineDelivery::AwaitingKey) {
            return Ok(());
        }
        if self
            .routine_context(key)
            .and_then(|context| context[ROUTINE_DELIVERY_DEADLINE_FIELD].as_u64())
            .is_some_and(|deadline| now() >= deadline)
        {
            return Err("routine_delivery_deadline".into());
        }
        let mut next = self.snapshot.clone();
        next.head_injection
            .as_mut()
            .ok_or("missing routine attempt")?
            .routine_delivery = Some(RoutineDelivery::Approved);
        self.commit(next)
    }

    pub(super) fn routine_delivery_closed(&self, key: &AttemptRef) -> bool {
        self.snapshot.head_injection.as_ref().is_some_and(|head| {
            key.matches(head) && head.routine_delivery == Some(RoutineDelivery::Closed)
        })
    }

    fn settle_routine(
        &mut self,
        (namespace, ticket): (&str, Ticket),
        original: &PendingQueueItem,
        context: &Value,
        committed: bool,
        now: u64,
    ) -> Result<Disposition, String> {
        if self.pending.is_some() {
            self.recover()?;
        }
        if self.snapshot.namespace.as_deref() != Some(namespace) {
            return Err("owner namespace mismatch".into());
        }
        let receipt = ticket.receipt(original);
        let context_digest = admission::digest(context);
        let binds = || {
            self.snapshot
                .admission_binds
                .iter()
                .filter(|bind| bind.receipt == receipt)
        };
        if let Some(saved) = self.snapshot.routine_withdrawals.get(&receipt) {
            if saved.context_digest != context_digest {
                return Err("withdrawal context mismatch".into());
            }
            let disposition = if let Some(reason) = &saved.rejection {
                Disposition::Rejected(reason.clone())
            } else if saved.unconfirmed {
                Disposition::Unconfirmed
            } else {
                Disposition::Withdrawn
            };
            if self
                .front_grant
                .as_ref()
                .or(self.front_claim.as_ref())
                .is_some_and(|front| admission::same_original(&front.1, original))
            {
                self.revoke_front();
                self.held = None;
            }
            return Ok(disposition);
        }
        let turn = self.exact_turn(&ticket, original)?;
        if let Some(saved) = Self::context_in(&self.snapshot, &receipt) {
            if saved.execution.as_ref() != Some(context) {
                return Err("owner execution context mismatch".into());
            }
        } else if !matches!(
            turn,
            admission::TurnBind::Absent | admission::TurnBind::Unknown
        ) {
            return Err("owner execution context missing".into());
        }
        if matches!(turn, admission::TurnBind::Settled(_)) {
            return Ok(Disposition::Submitted);
        }

        let queued = binds().find_map(|bind| match &bind.at {
            BindAt::Queued { index, item }
                if self.snapshot.queued_digest(*index).as_ref() == Some(item) =>
            {
                Some(*index)
            }
            _ => None,
        });
        let matches = |head: &InputAttempt| admission::same_original(&head.original, original);
        if let Some(head) = self
            .snapshot
            .head_injection
            .as_ref()
            .filter(|head| matches(head))
        {
            if head.members().count() != 1 || queued != Some(0) {
                return Err("routine attempt does not own its exact original".into());
            }
            if head.phase != HeadPhase::Reserved
                && head.routine_delivery != Some(RoutineDelivery::AwaitingKey)
            {
                let mut next = self.snapshot.clone();
                let head = next
                    .head_injection
                    .as_mut()
                    .ok_or("missing routine attempt")?;
                if head.routine_delivery != Some(RoutineDelivery::Closed) {
                    head.routine_delivery = Some(RoutineDelivery::Closed);
                    self.commit(next)?;
                }
                return Ok(Disposition::Unconfirmed);
            }
            let mut next = self.snapshot.clone();
            let head = next
                .head_injection
                .take()
                .ok_or("missing routine attempt")?;
            next.rebind_queued(&head);
            next.take_cancelled(0, now);
            self.finish_routine_withdrawal(next, receipt, (context_digest, false, None), true)?;
            if let Some(attempt) = head.attempt {
                crate::services::tui_prompt_dedupe::withdraw_injected_steer(
                    &attempt.provider,
                    &attempt.target.owner,
                    &attempt.nonce,
                );
            }
            return Ok(Disposition::Withdrawn);
        }

        let retained = self
            .snapshot
            .retained_inputs
            .iter()
            .position(|entry| matches(&entry.input));
        if let Some(index) = retained {
            let entry = &self.snapshot.retained_inputs[index];
            if !matches!(
                entry.disposition,
                Some(RetainedDisposition::KnownNotSent | RetainedDisposition::OpaqueUnsent)
            ) {
                return Ok(Disposition::Unconfirmed);
            }
            if entry.input.members().count() != 1
                || Self::context_in(&self.snapshot, &receipt).is_none()
            {
                return Err("retained routine does not own its exact original".into());
            }
            let mut next = self.snapshot.clone();
            let entry = next.retained_inputs.remove(index);
            if control::owes_cancelled(&entry) {
                next.owe_attempt(&entry.input, TerminalOutcome::Cancelled, now);
            }
            next.rebind_queued(&entry.input);
            if let Some(index) = next
                .items
                .iter()
                .position(|item| admission::same_original(item, original))
            {
                next.take_cancelled(index, now);
            }
            self.finish_routine_withdrawal(
                next,
                receipt,
                (context_digest, false, None),
                queued == Some(0),
            )?;
            return Ok(Disposition::Withdrawn);
        }

        let mut next = self.snapshot.clone();
        if let Some(index) = queued {
            if index < control::untried(self)
                || !admission::same_original(&next.items[index], original)
            {
                return Err("queued routine does not own its exact original".into());
            }
            next.take_cancelled(index, now);
        } else if self
            .snapshot
            .items
            .iter()
            .any(|item| admission::same_original(item, original))
        {
            return Err("routine original without exact admission bind".into());
        }
        let unconfirmed =
            queued.is_none() && (committed || !matches!(turn, admission::TurnBind::Absent));
        self.finish_routine_withdrawal(
            next,
            receipt,
            (context_digest, unconfirmed, None),
            queued == Some(0),
        )?;
        if unconfirmed {
            // History may have aged out or been removed independently. The sealed ticket can no
            // longer admit, but absence supplies no positive proof about a previous write.
            return Ok(Disposition::Unconfirmed);
        }
        Ok(Disposition::Withdrawn)
    }

    fn finish_routine_withdrawal(
        &mut self,
        mut next: SnapshotV2,
        receipt: String,
        (context_digest, unconfirmed, rejection): (String, bool, Option<String>),
        revoke: bool,
    ) -> Result<(), String> {
        next.prune_readiness_holds();
        next.admission_binds.retain(|bind| bind.receipt != receipt);
        next.remember_routine_withdrawal(receipt, (context_digest, unconfirmed, rejection));
        self.commit(next)?;
        if revoke {
            self.revoke_front();
            self.held = None;
        }
        Ok(())
    }
}

impl SnapshotV2 {
    pub(super) fn remember_routine_withdrawal(
        &mut self,
        receipt: String,
        (context_digest, unconfirmed, rejection): (String, bool, Option<String>),
    ) {
        if !self.admission_receipts.contains(&receipt) {
            self.admission_receipts.push(receipt.clone());
        }
        self.routine_withdrawals.insert(
            receipt,
            RoutineWithdrawal {
                context_digest,
                unconfirmed,
                rejection,
            },
        );
    }
}

impl ChannelMailboxHandle {
    pub const ROUTINE_DELIVERY_DEADLINE: &str = ROUTINE_DELIVERY_DEADLINE_FIELD;

    pub async fn settle_routine_input(
        &self,
        (namespace, ticket): (String, String),
        original: PendingQueueItem,
        context: Value,
        committed: bool,
    ) -> Result<Disposition, String> {
        let ticket = Ticket::new(&ticket)?;
        self.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("owner not adopted")?;
            owner.settle_routine(
                (&namespace, ticket),
                &original,
                &context,
                committed,
                origin::now_ms(),
            )
        })
        .await
    }

    /// Remove a still-unreserved routine front and persist the refusal under its exact ticket.
    pub async fn reject_queued_routine(
        &self,
        (front, number): ((Option<String>, PendingQueueItem), u64),
        context: Value,
        reason: String,
    ) -> Result<(), String> {
        let ticket = Ticket::new(front.0.as_deref().ok_or("routine ticket missing")?)?;
        self.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("owner not adopted")?;
            let receipt = ticket.receipt(&front.1);
            if owner.pending.is_some()
                || owner.snapshot.head_injection.is_some()
                || owner.claim_number() != number
                || !owner.claimed(front.1.message_id, &front)
                || owner
                    .front()
                    .as_ref()
                    .is_none_or(|current| !is_front(current, &front))
                || Owner::context_in(&owner.snapshot, &receipt)
                    .and_then(|saved| saved.execution.as_ref())
                    != Some(&context)
                || context["origin"] != "routine"
            {
                return Err("routine rejection lost its exact front".into());
            }
            let mut next = owner.snapshot.clone();
            next.owe_queued([0], TerminalOutcome::Failed, origin::now_ms());
            next.items.remove(0);
            next.unbind_item(0);
            let rejection = (admission::digest(&context), false, Some(reason));
            owner.finish_routine_withdrawal(next, receipt, rejection, true)
        })
        .await
    }

    pub async fn queued_routine_rejection(
        &self,
        ticket: String,
        original: PendingQueueItem,
        context: Value,
    ) -> Result<Option<String>, String> {
        let receipt = Ticket::new(&ticket)?.receipt(&original);
        self.v2_request(move |slot| {
            let owner = slot.as_ref().ok_or("owner not adopted")?;
            Ok(owner
                .snapshot
                .routine_withdrawals
                .get(&receipt)
                .filter(|saved| saved.context_digest == admission::digest(&context))
                .and_then(|saved| saved.rejection.clone()))
        })
        .await
    }
}
