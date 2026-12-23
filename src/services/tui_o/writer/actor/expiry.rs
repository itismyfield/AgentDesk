use std::collections::BTreeMap;

use super::super::diagnostics::piece;
use super::super::owed::acked;
use super::super::reply_anchor::ReplyRef;
use super::*;
use crate::services::tui_o::shadow::UnitKind;
use crate::services::tui_o::store::ledger::exclusion_reason::OUTPUT_EXPIRED;
use crate::services::tui_o::store::ledger::{LedgerEntry, LedgerState, SettledCoord};

fn unposted(ledger: &LedgerState, item: &Derived) -> Option<UnitKey> {
    let key = &piece(item)?.unit_key;
    (key.kind != UnitKind::InputNotice && !acked(ledger, item)).then(|| key.clone())
}

fn replied_at(item: &Derived) -> Option<SettledCoord> {
    match piece(item)?.reply.as_ref()? {
        ReplyRef::At(at) | ReplyRef::Progress(Some(at)) | ReplyRef::Thinking(Some(at), _) => {
            Some(SettledCoord::new(at.source.clone(), at.range.clone()))
        }
        _ => None,
    }
}

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink, B: BindingEvents> Actor<P, L, A, B> {
    pub(super) async fn expire_sources(&mut self, now: std::time::SystemTime) {
        if self.writer.is_stopped() || self.writer.store().ledger().violation().is_some() {
            return;
        }
        let expired = self
            .sources
            .expire_turns(&mut self.deriver, self.writer.store(), now);
        if expired.is_empty() {
            return;
        }
        let ledger = self.writer.store().ledger();
        let state = ledger.input_notices();
        let notices = state.evidence.iter().filter_map(|(id, evidence)| {
            if state.unresolved.contains_key(id) || state.terminal(ledger, id, evidence) {
                return None;
            }
            let coord = SettledCoord::from(evidence.record.clone());
            Some((evidence.unit_key.clone()?, coord))
        });
        let owed = self.owed.iter().filter_map(|item| {
            let key = unposted(ledger, item)?;
            let coord = self.deriver.owed_coord(item).or_else(|| replied_at(item))?;
            Some((key, coord))
        });
        let verified = self.verified.iter().flat_map(|log| &log.work);
        let verified = verified.filter_map(|work| {
            let coord = SettledCoord::new(work.source.clone(), work.range.clone());
            Some((unposted(ledger, &work.derived)?, coord))
        });
        let closing: BTreeMap<_, _> = notices
            .chain(owed)
            .chain(verified)
            .filter(|(_, coord)| expired.contains(&coord.source))
            .collect();
        for (unit_key, coord) in closing {
            let entry = LedgerEntry::Excluded {
                unit_key,
                reason: OUTPUT_EXPIRED.into(),
                settled_coord: Some(coord),
            };
            if self.writer.record(entry).is_err() {
                return;
            }
        }
        let ledger = self.writer.store().ledger();
        let closed = |key: &UnitKey| ledger.excluded(key) == Some(OUTPUT_EXPIRED);
        let kept = |item: &Derived| piece(item).is_none_or(|piece| !closed(&piece.unit_key));
        self.owed.retain(kept);
        if let Some(log) = &mut self.verified {
            log.work.retain(|work| kept(&work.derived));
        }
        self.deriver.retain_owed_coords(&self.owed);
        let open = ledger.unresolved();
        if open.is_some_and(|(_, piece)| closed(&piece.unit_key)) {
            let _ = Box::pin(self.writer.settle_open()).await;
        }
    }
}
