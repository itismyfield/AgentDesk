use super::super::super::actor::native_input::Snapshot;
use super::super::super::input_facts::native::with_devices;
use super::super::Cursor;
use super::{BindingEvents, Lookup, NativeBindings, NativeSources, SourceId, Sources, held};
use crate::services::tui_o::shadow::SourceBinding;

impl NativeSources {
    pub(in super::super) fn defer(&mut self, cursor: &Cursor) {
        self.anchors.track(&cursor.source);
        self.seeds.remove(&cursor.source);
        self.deferred.insert(cursor.source.clone(), cursor.clone());
        self.source_revision = self.source_revision.wrapping_add(1);
    }

    pub(super) fn offer_prefix(&self, channel: u64, source: &SourceId) -> Option<(u64, bool)> {
        if let Some(cursor) = self.deferred.get(source) {
            return Some((cursor.captured_through, true));
        }
        let seed = self.seeds.get(source)?;
        let prefix = seed
            .projection()
            .inspect_err(|e| held(channel, (None, 0), "projection", e))
            .ok()?;
        Some((prefix.through(), false))
    }
}

impl<B: BindingEvents> Sources<B> {
    pub(super) async fn restore_deferred(
        &mut self,
        source: &SourceId,
        devices: &[u64],
        snapshot: &Snapshot,
        index: Option<&NativeBindings>,
    ) -> Result<bool, String> {
        let Some(native) = &self.native else {
            return Ok(false);
        };
        let Some(cursor) = native.deferred.get(source) else {
            return Ok(false);
        };
        let binding = SourceBinding {
            channel_id: self.channel,
            provider: self.provider,
            source: source.clone(),
        };
        let owes = snapshot.registrations.iter().any(|r| {
            !r.not_sent
                && (r.candidate || r.barrier.is_some())
                && with_devices(r.clone(), devices).matches(&binding)
        });
        let idle = snapshot.has_open_barrier
            && index.is_some_and(|index| {
                Lookup::Latest.event(index, source).is_some_and(|event| {
                    index
                        .latest_bound()
                        .is_some_and(|last| last.seq == event.seq)
                })
            });
        if !owes && !idle {
            native
                .anchors
                .settle(source, (cursor.captured_through, String::new()), || {
                    Ok(Vec::new())
                });
            return Ok(false);
        }
        let cursor = cursor.clone();
        self.reopen_native(&cursor)
            .await
            .map_err(|failed| format!("{:?}", failed.halt_at(source)))?;
        Ok(true)
    }
}
