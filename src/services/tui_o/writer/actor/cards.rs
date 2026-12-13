use super::*;
use crate::services::tui_o::store::ledger::tool_cards::CardEntry;
use tokio::time::Instant;

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink, B: BindingEvents> Actor<P, L, A, B> {
    pub(super) fn card_deadline(&self) -> Option<Instant> {
        self.deriver.cards.as_ref()?.deadline()
    }

    pub(super) fn stage_tool_cards(&mut self, expire: bool) -> bool {
        if self.writer.is_stopped() {
            return false;
        }
        let Some(cards) = &mut self.deriver.cards else {
            return false;
        };
        if expire {
            for derived in cards.expire(Instant::now()) {
                if let Some(log) = &mut self.verified {
                    let rows = cards.closed.last().expect("timed card membership");
                    if let Err(detail) = log.owe_timed_card(derived, rows) {
                        self.writer.stop(WriterAlarm::LedgerViolation {
                            detail: detail.into(),
                        });
                        return false;
                    }
                } else {
                    self.owed.push_back(derived);
                }
            }
        }
        let closed = std::mem::take(&mut cards.closed);
        let ready = !closed.is_empty();
        for rows in closed {
            if let Some(log) = &mut self.verified {
                log.record_card_members(&rows);
            }
            if self
                .writer
                .record(CardEntry::Closed { rows }.into())
                .is_err()
            {
                return false;
            }
        }
        ready
    }

    pub(super) async fn edit_tool_cards(&mut self) {
        let Some(cards) = &mut self.deriver.cards else {
            return;
        };
        for key in cards.edits.due(Instant::now()) {
            let edit = cards.edits.edit(&key);
            if self.writer.edit_card(&key, edit).await {
                cards.edits.ack(&key);
            }
        }
    }
}
