use std::collections::BTreeMap;

use super::super::diagnostics::piece;
use super::super::owed::acked;
use super::super::reply_anchor::ReplyRef;
use super::*;
use crate::services::tui_o::shadow::{SourceId, UnitKind};
use crate::services::tui_o::store::ledger::exclusion_reason::OUTPUT_EXPIRED;
use crate::services::tui_o::store::ledger::input_notices::{
    NoticeEntry, RecordId, RetainedNoticeEvidence, Settled, Settlement,
};
use crate::services::tui_o::store::ledger::{LedgerEntry, LedgerState, SettledCoord};

fn unposted(ledger: &LedgerState, item: &Derived) -> Option<UnitKey> {
    let key = &piece(item)?.unit_key;
    (key.kind != UnitKind::InputNotice && !acked(ledger, item)).then(|| key.clone())
}

fn replied_at(item: &Derived) -> Option<SettledCoord> {
    match piece(item)?.reply.as_ref()? {
        ReplyRef::At(at)
        | ReplyRef::Answer(Some(at), _)
        | ReplyRef::Progress(Some(at))
        | ReplyRef::Thinking(Some(at), _) => {
            Some(SettledCoord::new(at.source.clone(), at.range.clone()))
        }
        _ => None,
    }
}

fn unsettled_notices<'a>(
    ledger: &'a LedgerState,
    sources: &'a HashSet<SourceId>,
) -> impl Iterator<Item = (&'a RecordId, &'a RetainedNoticeEvidence)> {
    let state = ledger.input_notices();
    state.evidence.iter().filter_map(move |(id, evidence)| {
        let open = sources.contains(&id.0)
            && !state.unresolved.contains_key(id)
            && !state.terminal(ledger, id, evidence);
        open.then_some((id, evidence.as_ref()))
    })
}

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink, B: BindingEvents> Actor<P, L, A, B> {
    fn unposted_of(&mut self, sources: &HashSet<SourceId>) -> BTreeMap<UnitKey, SettledCoord> {
        let ledger = self.writer.store().ledger();
        let owed = self.owed.iter().filter_map(|item| {
            let key = unposted(ledger, item)?;
            let coord = self.deriver.owed_coord(item).or_else(|| replied_at(item))?;
            Some((key, coord))
        });
        owed.filter(|(_, coord)| sources.contains(&coord.source))
            .collect()
    }

    pub(super) async fn expire_sources(&mut self, now: std::time::SystemTime) {
        self.writer.undecided.clear();
        if self.writer.is_stopped() || self.writer.store().ledger().violation().is_some() {
            return;
        }
        let expired = match self
            .sources
            .expire_turns(&mut self.deriver, self.writer.store(), now)
        {
            Ok(expired) if expired.is_empty() => return,
            Ok(expired) => expired,
            Err(undecided) => {
                let mut held: HashSet<_> = self.unposted_of(&undecided).into_keys().collect();
                let notices = unsettled_notices(self.writer.store().ledger(), &undecided);
                held.extend(notices.filter_map(|(_, evidence)| evidence.unit_key.clone()));
                self.writer.undecided = held;
                return;
            }
        };
        let bodies = self.unposted_of(&expired);
        let bodies = bodies
            .into_iter()
            .map(|(unit_key, coord)| LedgerEntry::Excluded {
                unit_key,
                reason: OUTPUT_EXPIRED.into(),
                settled_coord: Some(coord),
            });
        let notices = unsettled_notices(self.writer.store().ledger(), &expired).map(|(id, _)| {
            let settlement = Settlement {
                proof: Settled::Retention,
                expired_after: None,
            };
            let entry = NoticeEntry::Settled {
                record: id.into(),
                settlement: Box::new(settlement),
            };
            LedgerEntry::InputNotice {
                entry: Box::new(entry),
            }
        });
        let closing: Vec<_> = notices.chain(bodies).collect();
        for entry in closing {
            if self.writer.record(entry).is_err() {
                return;
            }
        }
        let ledger = self.writer.store().ledger();
        let closed = |key: &UnitKey| ledger.excluded(key) == Some(OUTPUT_EXPIRED);
        let kept = |item: &Derived| piece(item).is_none_or(|piece| !closed(&piece.unit_key));
        self.owed.retain(kept);
        self.deriver.retain_owed_coords(&self.owed);
        let open = ledger.unresolved();
        if open.is_some_and(|(_, piece)| closed(&piece.unit_key)) {
            let _ = Box::pin(self.writer.settle_open()).await;
        }
    }
}
