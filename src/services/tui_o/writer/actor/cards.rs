use super::*;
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
        self.owed.iter().any(pending) || self.writer.has_local_tool_card_retry()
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
                self.owed.push_back(derived);
            }
        }
        let entries = std::mem::take(&mut cards.entries);
        let ready = !entries.is_empty();
        for entry in entries {
            if self.writer.record(entry.into()).is_err() {
                return false;
            }
        }
        ready
    }

    pub(super) async fn edit_tool_cards(&mut self) {
        let now = Instant::now();
        if self.deriver.cards.as_ref().is_none_or(|cards| {
            cards.post_deadline().is_some() || cards.edits.deadline().is_none_or(|due| now < due)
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
