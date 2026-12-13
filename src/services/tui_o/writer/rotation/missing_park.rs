use super::*;
use crate::services::tui_o::store::rotation::SettledParkedPrefix;
use std::collections::btree_map::Entry;

impl<B: BindingEvents> Sources<B> {
    pub(super) fn replay_cursor(
        &mut self,
        store: &mut ChannelStore,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        source: (&SourceId, &str),
        replay: &mut ResumeReplay,
        bindings: Option<&[BindingEvent]>,
    ) -> Result<bool, WriterAlarm> {
        if self.defer_replay(deriver, source.0) {
            return Ok(false);
        }
        let mut captured_any = false;
        let records = &mut replay.records;
        replay.costs.spool_calls += 1;
        add_elapsed(&mut replay.costs.spool, || {
            store.for_each_frame(source.0, |frame, identity_version| {
                if let SpoolFrame::Record(record) = frame {
                    *records += 1;
                    captured_any = true;
                    self.owe_frame(deriver, owed, source, &record, (identity_version, bindings));
                }
            })
        })
        .map_err(halted("spool replay"))?;
        self.finish_source(store, deriver, owed, source.0, bindings)?;
        Ok(captured_any)
    }

    pub(super) fn park_missing<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        index: usize,
        unsealed: bool,
    ) -> bool {
        let reader = &self.readers[index];
        let Some(cursor) = writer.store().cursor(&reader.source) else {
            return false;
        };
        let superseded = self.current.historical(&reader.source);
        if cursor.retired
            || (!superseded && self.archived_source(&reader.source))
            || reader.drain_to.is_some()
            || !(superseded || self.producer_absent)
            || (!superseded && unsealed)
            || !matches!(
                Fingerprint::path(&reader.source),
                Err((SourceAnomalyKind::Missing, _))
            )
        {
            return false;
        }
        if let Entry::Vacant(entry) = self.rotation.missing_parked.entry(reader.key.clone()) {
            tracing::warn!(target: super::PARK_LOG_TARGET, channel = self.channel,
                path = %reader.source.path.display(), captured_through = cursor.captured_through,
                "[tui_o] missing source parked; later bytes cannot be recovered");
            entry.insert(None);
            self.dirty = true;
        }
        self.readers[index].parked = true;
        true
    }

    fn parked_replay_boundary(&self, cursor: &Cursor, key: &str) -> Option<(u64, u64)> {
        let historical = self.current.historical(&cursor.source);
        if cursor.retired
            || (!historical && (!self.producer_absent || self.archived_source(&cursor.source)))
            || self.rotation.successors.get(key).is_some_and(|next| {
                next.drain_to
                    .is_some_and(|end| end > cursor.captured_through)
            })
        {
            return None;
        }
        // A fork or provisional start can change which records it owes on a later resume.
        match self.rotation.links.get(key) {
            None => Some((0, 0)),
            Some(link) if link.parent.is_none() && link.hot_candidate.is_none() => {
                match link.boundary {
                    Boundary::Owed { from } => Some((link.seq, from)),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    pub(super) fn settled_parked_replay(&self, cursor: &Cursor, key: &str) -> Option<bool> {
        let mark = self.rotation.missing_parked.get(key)?.as_ref()?;
        let boundary = self.parked_replay_boundary(cursor, key)?;
        (mark.through == cursor.captured_through
            && mark.prefix_hash == cursor.prefix_hash
            && (mark.bind_seq, mark.owed_from) == boundary)
            .then_some(mark.captured_any)
    }

    pub(in crate::services::tui_o::writer) fn record_settled_parked<
        P: DiscordPort,
        L: DeliveryLease,
        A: AlarmSink,
    >(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        deriver: &UnitDeriver,
    ) -> Result<(), WriterAlarm> {
        let mut changed = false;
        for reader in self.readers.iter().filter(|reader| {
            reader.parked
                && !self.refined.contains(&reader.source)
                && !deriver.has_pending_parked_projection(&reader.source.path)
        }) {
            let Some(cursor) = writer.store().cursor(&reader.source) else {
                continue;
            };
            let Some((bind_seq, owed_from)) = self.parked_replay_boundary(cursor, &reader.key)
            else {
                continue;
            };
            if self.settled_parked_replay(cursor, &reader.key).is_some() {
                continue;
            }
            let mark = SettledParkedPrefix {
                through: cursor.captured_through,
                prefix_hash: cursor.prefix_hash.clone(),
                bind_seq,
                owed_from,
                captured_any: reader.captured_any,
            };
            self.rotation
                .missing_parked
                .insert(reader.key.clone(), Some(mark));
            changed = true;
        }
        if changed {
            self.dirty = true;
            self.flush(writer)?;
        }
        Ok(())
    }
}
