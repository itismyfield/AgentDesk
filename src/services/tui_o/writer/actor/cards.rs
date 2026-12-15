use super::*;
use crate::services::tui_o::store::ledger::tool_cards::CardEntry;
use tokio::time::Instant;

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink, B: BindingEvents> Actor<P, L, A, B> {
    pub(super) fn card_deadline(&mut self) -> Option<Instant> {
        let cards = self.deriver.cards.as_ref()?;
        let first_post = cards.post_deadline();
        let edit = cards.edits.deadline();
        first_post.or_else(|| edit.filter(|_| !self.card_post_owed()))
    }

    fn card_post_owed(&mut self) -> bool {
        let pending = |work: &Derived| super::super::owed::card_key(work).is_some();
        self.owed.iter().any(pending)
            || self
                .verified
                .as_ref()
                .is_some_and(|log| log.work.iter().any(|work| pending(&work.derived)))
            || self.writer.has_local_tool_card_retry()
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
        let now = Instant::now();
        if !self.deriver.cards.as_ref().is_some_and(|cards| {
            cards.post_deadline().is_none()
                && cards
                    .edits
                    .deadline()
                    .is_some_and(|deadline| deadline <= now)
        }) || self.card_post_owed()
        {
            return;
        }
        let cards = self
            .deriver
            .cards
            .as_mut()
            .expect("tool card edits checked");
        for key in cards.edits.due(now) {
            let edit = cards.edits.edit(&key);
            if self.writer.edit_card(&key, edit).await {
                cards.edits.ack(&key);
            }
        }
    }
}
