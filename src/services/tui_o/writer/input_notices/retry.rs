use super::{AlarmSink, ChannelWriter, DeliveryLease, Derived, DiscordPort, PieceWork};
use crate::services::tui_o::shadow::UnitKind;

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> ChannelWriter<P, L, A> {
    pub(in crate::services::tui_o::writer) fn notice_delivery_ready(
        &mut self,
        item: &Derived,
    ) -> bool {
        let Derived::Piece(piece) = item else {
            return true;
        };
        if piece.unit_key.kind != UnitKind::InputNotice {
            return true;
        }
        let ledger = self.store.ledger();
        if super::super::owed::acked(ledger, item) {
            self.notice_missing.remove(&piece.unit_key);
            return true;
        }
        let id = piece.notice_origin.as_ref().map(|origin| {
            let record = &origin.record;
            (record.source.clone(), record.start, record.end)
        });
        if self.notice_missing.contains(&piece.unit_key) {
            if !id.is_some_and(|id| ledger.input_notices().evidence.contains_key(&id)) {
                return false;
            }
            self.notice_missing.remove(&piece.unit_key);
            return true;
        }
        id.is_none_or(|id| self.notice_cache.delivery_ready(&id))
    }

    pub(super) fn defer_notice_delivery(&mut self, piece: &PieceWork) {
        if piece.unit_key.kind == UnitKind::InputNotice
            && let Some(origin) = piece.notice_origin.as_deref()
        {
            let id = (
                origin.record.source.clone(),
                origin.record.start,
                origin.record.end,
            );
            if !self
                .store
                .ledger()
                .input_notices()
                .evidence
                .contains_key(&id)
            {
                self.notice_missing.insert(piece.unit_key.clone());
            } else {
                self.notice_missing.remove(&piece.unit_key);
                self.notice_cache.defer_delivery(id);
            }
        }
    }
}
