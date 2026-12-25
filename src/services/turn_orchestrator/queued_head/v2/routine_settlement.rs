use super::{source_admission as admission, *};
use crate::db::turns::TerminalOutcome;
use serde_json::Value;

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

    fn finish_routine_withdrawal(
        &mut self,
        mut next: SnapshotV2,
        receipt: String,
        (context_digest, unconfirmed, rejection): (String, bool, Option<String>),
        revoke: bool,
    ) -> Result<(), String> {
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
                || !owner.owns_claim(&front, number)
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
            let rejection = (admission::digest(&context), false, Some(reason));
            owner.finish_routine_withdrawal(next, receipt, rejection, true)
        })
        .await
    }
}
