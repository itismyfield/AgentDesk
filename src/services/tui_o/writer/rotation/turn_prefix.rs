use super::*;
use crate::services::tui_o::shadow::CapturedRecord;
use crate::services::tui_o::shadow::capture::{MAX_PARTIAL_BYTES, PrefixConsumer};
use std::{io, ops::Range};

struct Rows<F> {
    range: Range<u64>,
    record: CapturedRecord,
    observe: F,
    error: Option<&'static str>,
}

impl<F: FnMut(&CapturedRecord) -> Result<(), &'static str>> PrefixConsumer for Rows<F> {
    fn prefix_bytes(&mut self, bytes: &[u8]) {
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            if self.error.is_some() || self.record.start >= self.range.end {
                break;
            }
            self.record.end += part.len() as u64;
            let complete = part.last() == Some(&b'\n');
            if self.range.contains(&self.record.start) && self.record.end <= self.range.end {
                let body = &part[..part.len() - usize::from(complete)];
                if self.record.line.len() + body.len() > MAX_PARTIAL_BYTES + MAX_READ_BYTES as usize
                {
                    self.error = Some("collected turn record exceeds capture bounds");
                    break;
                }
                self.record.line.extend_from_slice(body);
                if complete {
                    self.error = (self.observe)(&self.record).err();
                }
            }
            if complete {
                self.record.start = self.record.end;
                self.record.line.clear();
            }
        }
    }
}

impl<B: BindingEvents> Sources<B> {
    pub(super) fn open_turn_prefix(
        &mut self,
        store: &ChannelStore,
        cursor: &Cursor,
        regrowth: bool,
    ) -> io::Result<(Option<SourceCapture>, u64)> {
        let source = &cursor.source;
        let needs_parent = self
            .lineage_parent(&source_key(source))
            .is_some_and(|p| !self.lineage.contains_key(&source_key(p)));
        let fd = regrowth
            .then(|| {
                self.readers
                    .iter()
                    .find(|r| &r.source == source)
                    .and_then(|reader| reader.capture.as_ref())
            })
            .flatten();
        let mut open = |observer: &mut dyn PrefixConsumer| {
            if let Some(fd) = fd {
                return fd
                    .validate_retained_prefix(
                        cursor.captured_through,
                        &cursor.prefix_hash,
                        observer,
                    )
                    .map(|len| (None, len));
            }
            let capture = if !cursor.retired || regrowth {
                owe::open_native_with(
                    &mut self.native,
                    self.channel,
                    self.provider,
                    cursor,
                    observer,
                )?
            } else {
                SourceCapture::reopen_with_prefix(
                    source.clone(),
                    cursor.captured_through,
                    &cursor.prefix_hash,
                    observer,
                )?
                .0
            };
            let len = if regrowth {
                capture.reopened_len(cursor.captured_through)?
            } else {
                cursor.captured_through
            };
            Ok((Some(capture), len))
        };
        let gc = store.ledger().gc_segments(source);
        let Some((&(mut start, _), &(_, end))) = gc.first().zip(gc.last()) else {
            return open(&mut ());
        };
        let link = self.rotation.link(source);
        if let Some(link) = link {
            let Boundary::Owed { from } = link.boundary else {
                return open(&mut ());
            };
            start = start.max(from);
        }
        if needs_parent {
            let capture = open(&mut ())?;
            self.collected_turns.insert(source.clone(), None);
            return Ok(capture);
        }
        let version = store.turn_versions(source);
        let mut seed = UnitDeriver::turn_seed(self.channel, self.provider, source);
        let mut seen = HashSet::new();
        let mut rows = Rows {
            range: start..if regrowth {
                cursor.captured_through
            } else {
                end
            },
            record: CapturedRecord {
                start: 0,
                end: 0,
                line: Vec::new(),
            },
            observe: |row: &CapturedRecord| {
                if let Some(link) = link
                    && Self::masked(
                        self.provider,
                        &self.rotation,
                        &self.lineage,
                        link,
                        &row.line,
                    )?
                {
                    return Ok(());
                }
                seed.observe_collected_turn(row, version(row.start), &mut seen);
                Ok(())
            },
            error: None,
        };
        let capture = open(&mut rows)?;
        if let Some(error) = rows.error {
            return Err(io::Error::other(error));
        }
        self.collected_turns.insert(source.clone(), Some(seed));
        Ok(capture)
    }

    pub(super) fn pending_turn(&self, source: &SourceId) -> bool {
        matches!(self.collected_turns.get(source), Some(None))
    }

    pub(super) fn prepare_pending_turn(
        &mut self,
        store: &mut ChannelStore,
        deriver: &mut UnitDeriver,
        source: &SourceId,
        regrowth: bool,
    ) -> Result<bool, WriterAlarm> {
        if self.pending_turn(source) {
            let key = source_key(source);
            self.sync_parent(store, &key, deriver, None)?;
            if self
                .lineage_parent(&key)
                .is_some_and(|p| !self.lineage.contains_key(&source_key(p)))
            {
                if !self.refined.contains(source) {
                    self.refined.push(source.clone());
                }
                return Ok(false);
            }
            if let Some(cursor) = store.cursor(source) {
                match self.open_turn_prefix(store, cursor, regrowth) {
                    Ok(_) => {}
                    Err(e)
                        if !regrowth
                            && e.kind() == io::ErrorKind::NotFound
                            && renumbered::source_missing(source) =>
                    {
                        self.collected_turns.remove(source);
                    }
                    Err(e) => return Err(Reopen::from(e).halt_at(source)),
                }
            }
        }
        Ok(true)
    }

    pub(super) fn apply_turn_prefix(
        &mut self,
        deriver: &mut UnitDeriver,
        source: &SourceId,
    ) -> bool {
        if let Some(Some(seed)) = self.collected_turns.remove(source)
            && !deriver.requires_source_history(source)
        {
            deriver.restore_collected_turn(source, seed);
            return deriver.carries_turn(source);
        }
        false
    }
}
