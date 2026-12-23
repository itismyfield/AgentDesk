use super::*;
use crate::services::tui_o::store::ledger::{
    exclusion_reason::{OUTPUT_EXPIRED, STALE_BACKLOG},
    tool_cards::CardEntry,
};

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> ChannelWriter<P, L, A> {
    pub(in crate::services::tui_o::writer) async fn edit_card(
        &mut self,
        key: &crate::services::tui_o::shadow::UnitKey,
        edit: &super::super::tool_cards::edits::Edit,
    ) -> bool {
        if matches!(
            self.store.ledger().excluded(key),
            Some(STALE_BACKLOG | OUTPUT_EXPIRED)
        ) {
            return true;
        }
        let Some(target) = self.store.ledger().tool_card_message(key) else {
            return false;
        };
        self.edit_posted(
            target,
            edit.contents(),
            None,
            Some(
                CardEntry::Edited {
                    key: key.clone(),
                    statuses: edit.statuses(),
                }
                .into(),
            ),
        )
        .await
    }

    pub(in crate::services::tui_o::writer) async fn edit_posted(
        &mut self,
        (serial, id): (u64, u64),
        (content, original): (String, String),
        epoch: Option<u64>,
        receipt: Option<LedgerEntry>,
    ) -> bool {
        if self.is_stopped() || self.stopping() || !self.delivery_allowed(true) {
            return false;
        }
        let Some(_held) = self.lease.try_acquire(self.channel, serial) else {
            return false;
        };
        if let Some(epoch) = epoch {
            let ledger = self.store.ledger();
            let Some(p) = ledger.piece(serial) else {
                return false;
            };
            if self.gate.current().epoch() != Some(epoch)
                || p.outcome != Some(PieceOutcome::Posted(id))
                || ledger.excluded(&p.unit_key).is_some()
            {
                return false;
            }
            if !ledger.thought_translations.contains_key(&serial) {
                let seen = super::super::super::store::ledger::PostConfirmation::readback(
                    serial,
                    p,
                    id,
                    self.port.bot_id(),
                    &original,
                );
                if self
                    .record(LedgerEntry::ThoughtTranslation {
                        seen: Box::new(seen),
                        payload: content.clone(),
                    })
                    .is_err()
                {
                    return false;
                }
            }
        }
        let origin = self.store.ledger().output_origin(serial).cloned();
        let request = self
            .port
            .edit_tool_card(self.channel, id, content.clone(), original, origin);
        tokio::pin!(request);
        let outcome = match poll_fn(|cx| {
            Poll::Ready(
                self.gate
                    .admit(|owner| {
                        epoch
                            .is_none_or(|e| e == owner)
                            .then(|| request.as_mut().poll(cx))
                    })
                    .flatten(),
            )
        })
        .await
        {
            Some(Poll::Ready(outcome)) => outcome,
            Some(Poll::Pending) => match tokio::time::timeout(POST_TIMEOUT, request).await {
                Ok(outcome) => outcome,
                Err(error) => PostOutcome::Uncertain(error.to_string()),
            },
            None => return false,
        };
        match outcome {
            PostOutcome::Created(message)
                if message.id == id
                    && message.author_id == self.port.bot_id()
                    && message.content == content =>
            {
                tracing::info!(channel = self.channel, msg_id = id, "[tui_o] card edited");
            }
            PostOutcome::Refused(404) => {
                tracing::info!(channel = self.channel, msg_id = id, "[tui_o] card removed");
            }
            _ => {
                tracing::warn!(
                    channel = self.channel,
                    msg_id = id,
                    "[tui_o] card edit pending"
                );
                return false;
            }
        }
        receipt.is_none_or(|entry| self.record(entry).is_ok())
    }
}
