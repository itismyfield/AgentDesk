use super::{ChannelWriter, Step};
use crate::services::tui_o::shadow::UnitKey;
use crate::services::tui_o::writer::input_notices::evidence::before_migration_floor;
use crate::services::tui_o::writer::{AlarmSink, DeliveryLease, DiscordPort, WriterAlarm};
use std::collections::{BTreeSet, HashSet};

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> ChannelWriter<P, L, A> {
    pub(crate) fn reconcile_notice_migration(
        &mut self,
        admitted: &[UnitKey],
    ) -> Result<Vec<UnitKey>, Step> {
        if self.is_stopped() {
            return Err(Step::Stopped);
        }
        if let Some(detail) = self.store.ledger().violation().map(str::to_owned) {
            return Err(self.stop(WriterAlarm::LedgerViolation { detail }));
        }
        let ledger = self.store.ledger();
        let state = ledger.input_notices();
        if state.migration.is_none() {
            return Ok(Vec::new());
        }
        let admitted: HashSet<_> = admitted
            .iter()
            .filter(|key| !ledger.input_notice_settled(key))
            .collect();
        let blocked: HashSet<_> = state
            .unresolved
            .keys()
            .filter_map(|id| state.evidence.get(id)?.unit_key.as_ref())
            .collect();
        let ready: BTreeSet<_> = state
            .evidence
            .iter()
            .filter(|(id, _)| !state.settled.contains_key(*id))
            .filter_map(|(id, input)| {
                let key = input.unit_key.as_ref()?;
                let raw = input.raw_record()?;
                (admitted.contains(key)
                    && !blocked.contains(key)
                    && !state.imported.contains_key(key)
                    && input.payload.is_some()
                    && input.origin_at(id).is_some_and(|origin| {
                        !before_migration_floor(state, &origin.record, raw, Some(&origin))
                    }))
                .then_some(key)
            })
            .collect();
        Ok(ready.into_iter().cloned().collect())
    }
}
