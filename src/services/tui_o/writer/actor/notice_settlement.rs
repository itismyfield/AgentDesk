//! Record settlement removes only proven non-notice debt, independently of current pane liveness.
use super::*;
use crate::services::discord::session_notice::input_notice;
use crate::services::tui_o::store::ledger::LedgerEntry;
use crate::services::tui_o::store::ledger::input_notices::{
    NoticeEntry, NoticeEvidence, RecordId, Settled, Settlement,
};
use sha2::Digest;

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink, B: BindingEvents> Actor<P, L, A, B> {
    pub(super) fn changed_notices(&mut self) -> HashSet<RecordId> {
        let mut cache = std::mem::take(&mut self.writer.notice_cache);
        let selected = cache.select(self.writer.store());
        self.writer.notice_cache = cache;
        let mut pending = std::mem::take(&mut self.writer.notice_pending);
        let ledger = self.writer.store().ledger();
        let state = ledger.input_notices();
        pending.retain(|id, _| {
            state
                .evidence
                .get(id)
                .is_some_and(|e| !state.terminal(ledger, id, e))
        });
        self.writer.notice_pending = pending;
        selected
    }

    pub(super) fn settle_notice(&mut self, evidence: &NoticeEvidence) -> bool {
        if evidence
            .unit_key
            .as_ref()
            .is_some_and(|key| self.writer.store().ledger().latest_piece(key, 0).is_some())
        {
            return false;
        }
        let Some(prompt) = evidence.prompt.as_deref() else {
            return false;
        };
        if input_notice::input_notice_content(prompt).is_some()
            || !crate::services::tui_o::store::ledger::input_notices::policy_proven(prompt)
        {
            return false;
        }
        let digest = hex::encode(sha2::Sha256::digest(prompt.as_bytes()));
        let settled = self
            .writer
            .record(LedgerEntry::InputNotice {
                entry: Box::new(NoticeEntry::Settled {
                    record: evidence.record.clone(),
                    settlement: Box::new(Settlement {
                        proof: Settled::Policy {
                            prompt_sha256: digest,
                        },
                        expired_after: None,
                    }),
                }),
            })
            .is_ok();
        if settled {
            let record = &evidence.record;
            self.writer
                .notice_pending
                .remove(&(record.source.clone(), record.start, record.end));
        }
        settled
    }
}
