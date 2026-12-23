use super::*;
use crate::services::session_host::adopted;
use crate::services::tui_o::shadow::capture::file_identity;

const CHILD_SCAN: Duration = Duration::from_secs(2);

impl<B: BindingEvents> Sources<B> {
    pub(in crate::services::tui_o::writer) fn unattached_children(
        &mut self,
        store: &ChannelStore,
    ) -> Option<usize> {
        let Some(record) = adopted::by_channel(self.channel) else {
            return Some(0);
        };
        let adoption = record.external()?;
        let bound = adopted::source_id(&adoption.parent);
        let parent = renumbered::canonical(store.cursors(), &bound).ok()?;
        let provider = &record.owner.provider;
        let sid = &adoption.provider_session_id;
        let mut missing = 0;
        for (session_id, path) in adopted::child_transcripts(provider, sid, &parent.path).ok()? {
            let (dev, ino) = file_identity(&std::fs::metadata(&path).ok()?);
            let seen = SourceId {
                session_id,
                path,
                dev,
                ino,
            };
            let source = renumbered::canonical(store.cursors(), &seen).ok()?;
            missing += usize::from(store.cursor(&source).is_none());
        }
        if missing > 0 {
            self.child_scan = None;
        }
        Some(missing)
    }

    pub(super) fn attach_children<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
    ) -> Result<(), WriterAlarm> {
        let now = Instant::now();
        if self.child_scan.is_some_and(|due| now < due) {
            return Ok(());
        }
        let held = adopted::by_channel(self.channel);
        self.child_scan = held.is_some().then(|| now + CHILD_SCAN);
        let Some((record, seq)) = held.zip(self.checkpoint) else {
            return Ok(());
        };
        let Some(adoption) = record.external() else {
            return Ok(());
        };
        let bound = adopted::source_id(&adoption.parent);
        let parent = renumbered::canonical(writer.store().cursors(), &bound).map_err(halt)?;
        let children = match adopted::child_transcripts(
            &record.owner.provider,
            &adoption.provider_session_id,
            &parent.path,
        ) {
            Ok(children) => children,
            Err(error) => {
                tracing::warn!(channel = self.channel, %error, "adopted child scan incomplete");
                return Ok(());
            }
        };
        for (session_id, path) in children {
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            let (dev, ino) = file_identity(&meta);
            let seen = SourceId {
                session_id,
                path,
                dev,
                ino,
            };
            let source = renumbered::canonical(writer.store().cursors(), &seen).map_err(halt)?;
            let key = source_key(&source);
            if !self.rotation.links.contains_key(&key) {
                let link = SourceLink {
                    source: source.clone(),
                    seq,
                    parent: Some(parent.clone()),
                    committed_at: Utc::now(),
                    boundary: Boundary::Owed { from: 0 },
                    hot_candidate: None,
                };
                self.rotation.links.insert(key, link);
                self.dirty = true;
            }
            if writer.store().cursor(&source).is_some() {
                continue;
            }
            let cursor = Cursor::initial(source.clone());
            let Ok(capture) = self.reopen_native(&cursor) else {
                continue;
            };
            self.flush(writer)?;
            writer
                .store()
                .attach_source(&source)
                .map_err(halted("child source"))?;
            self.readers.push(Reader::new(source, Some(capture)));
        }
        self.flush(writer)
    }
}
