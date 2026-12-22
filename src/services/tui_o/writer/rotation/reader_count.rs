//! The reader count health alarms on: readers that may still be written. An old source whose
//! execution a later one replaced in its pane is left out while fully read.
//! The retention alarm also leaves out such Claude sources whose known dialogue age is still Young;
//! an AgeEligible one retires once its file is quiet, as a replaced Codex source does.

use std::sync::mpsc;

use super::*;
use crate::services::session_host::adopted;
use crate::services::tui_o::shadow::capture::Fingerprint;
use crate::services::tui_o::writer::RetainedReaderReason;
use crate::services::tui_o::writer::actor::automatic_age::{self, ClaudeAge};
use crate::services::tui_o::writer::actor::codex_retention::{Bind, last_bind, superseded};

impl<B: BindingEvents> Sources<B> {
    pub(in crate::services::tui_o::writer) fn publish_reader_count<
        P: DiscordPort,
        L: DeliveryLease,
        A: AlarmSink,
    >(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
    ) {
        let (mut raw, mut count) = (0, 0);
        let (claude, now) = (self.provider == ShadowProvider::Claude, SystemTime::now());
        let current = self.replacement_current();
        let mut stalled = Vec::new();
        let channel = self.channel;
        let bound = |reader: &&mut Reader| {
            reader.reading() && adopted::parent_of(channel, &reader.source).is_none()
        };
        for reader in self.readers.iter_mut().filter(bound) {
            raw += 1;
            if !current
                || !replaced(&self.rotation, reader)
                || reader.pending.is_some()
                || reader.drain_to.is_some()
                || !reader
                    .capture
                    .as_ref()
                    .is_some_and(|c| c.file_len().ok() == Some(c.captured_through()))
            {
                count += 1;
                continue;
            }
            let reason = if claude {
                retained_reason(reader, writer.store(), now)
            } else {
                Some(RetainedReaderReason::ProviderPolicy)
            };
            if let Some(reason) = reason {
                stalled.push((reader.key.clone(), reason));
            }
        }
        if count > MAX_READERS && !self.readers_alarmed {
            writer.alarm(WriterAlarm::TooManyReaders { count });
        }
        self.readers_alarmed = count > MAX_READERS;
        writer.reconcile_reader_count(count);
        writer.reconcile_retained_readers(raw, &stalled);
    }

    pub(super) fn read_replacements(
        &self,
        writer: &mut ChannelWriter<impl DiscordPort, impl DeliveryLease, impl AlarmSink>,
        through: Option<u64>,
    ) -> Option<Vec<BindingEvent>> {
        through
            .map(|seq| self.replacement_history(writer.store(), seq))
            .transpose()
            .map(|history| history.flatten().unwrap_or_default())
            .map_err(|detail| writer.alarm(self.log_unavailable(detail)))
            .ok()
    }

    /// The whole log by stored name, binds the delivery policy now holds included, since a later
    /// execution's policy holds every earlier one's; `None` unless every seq from 1 is this channel's.
    pub(super) fn replacement_history(
        &self,
        store: &ChannelStore,
        through: u64,
    ) -> Result<Option<Vec<BindingEvent>>, String> {
        let mut events = self.bindings.binding_history(self.channel)?;
        if events.last().map_or(0, |event| event.seq) < through {
            return Err(format!("binding history ends before checkpoint {through}"));
        }
        let mut whole = (events.iter().zip(1..))
            .all(|(event, seq)| event.seq == seq && event.channel_id == self.channel);
        for event in &mut events {
            renumbered::map_sources(event, |source| {
                let named = self.names.stored_name(store, source);
                whole &= named.is_some();
                named.unwrap_or_else(|| source.clone())
            });
        }
        Ok(whole.then_some(events))
    }

    pub(super) fn replaced_source(&self, reader: &Reader) -> bool {
        self.replacement_current() && replaced(&self.rotation, reader)
    }

    fn replacement_current(&self) -> bool {
        self.checkpoint
            .is_some_and(|seq| *self.notice.borrow() <= seq)
    }
}

fn replaced(rotation: &Rotation, reader: &Reader) -> bool {
    rotation
        .successors
        .get(&reader.key)
        .is_some_and(|next| next.replaced_by.is_some())
}

impl Reader {
    /// Its last dialogue, observed on the file as `fp` describes it, is at least seven days old.
    pub(super) fn dialogue_aged(&self, fp: &Fingerprint, now: SystemTime) -> bool {
        self.age.as_ref().is_some_and(|seen| {
            seen.fingerprint == *fp
                && matches!(&seen.age, AgeResult::Complete(ClaudeAge::Dialogue(last))
                    if automatic_age::old_enough(Some(*last), now))
        })
    }
}

pub(super) struct AgeObservation {
    fingerprint: Fingerprint,
    cursor: Cursor,
    age: AgeResult,
}

enum AgeResult {
    Pending(mpsc::Receiver<ClaudeAge>),
    Complete(ClaudeAge),
}

impl AgeResult {
    fn receive(&mut self) {
        let Self::Pending(worker) = self else { return };
        *self = Self::Complete(match worker.try_recv() {
            Ok(age) => age,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => ClaudeAge::Unverified,
        });
    }

    fn reason(&self, now: SystemTime) -> Option<RetainedReaderReason> {
        use RetainedReaderReason::*;
        match self {
            Self::Pending(_) => Some(AgeScanPending),
            Self::Complete(ClaudeAge::NoDialogue) => Some(AgeUnknown),
            Self::Complete(ClaudeAge::Unverified) => Some(AgeUnverified),
            Self::Complete(ClaudeAge::Dialogue(last)) => {
                automatic_age::old_enough(Some(*last), now).then_some(AgeEligible)
            }
        }
    }
}

/// A verified Young source is left out. Reuse the observation while the cursor and file agree.
fn retained_reason(
    reader: &mut Reader,
    store: &ChannelStore,
    now: SystemTime,
) -> Option<RetainedReaderReason> {
    let Some(fp) = (reader.capture.as_ref()).and_then(|c| c.fingerprint().ok()) else {
        return Some(RetainedReaderReason::AgeUnverified);
    };
    let Some(cursor) = store.cursor(&reader.source) else {
        return Some(RetainedReaderReason::AgeUnverified);
    };
    if Fingerprint::path(&reader.source).ok().as_ref() != Some(&fp) {
        return Some(RetainedReaderReason::AgeUnverified);
    }
    if let Some(seen) = &mut reader.age {
        seen.age.receive();
        let reusable = match &seen.age {
            AgeResult::Pending(_) => true,
            AgeResult::Complete(_) => seen.fingerprint == fp && &seen.cursor == cursor,
        };
        if reusable {
            return seen.age.reason(now);
        }
    }
    let age = if cursor.captured_through > automatic_age::MAX_BYTES {
        let (send, worker) = mpsc::channel();
        let (cursor, fp) = (cursor.clone(), fp.clone());
        tokio::task::spawn_blocking(move || {
            let _ = send.send(automatic_age::claude_age(&cursor, Some(&fp)));
        });
        AgeResult::Pending(worker)
    } else {
        AgeResult::Complete(automatic_age::claude_age(cursor, Some(&fp)))
    };
    let reason = age.reason(now);
    reader.age = Some(AgeObservation {
        fingerprint: fp,
        cursor: cursor.clone(),
        age,
    });
    reason
}

pub(in crate::services::tui_o::writer) fn project_replacements(
    rotation: &mut Rotation,
    history: &[BindingEvent],
    checkpoint: u64,
) {
    if rotation.successors.is_empty() {
        return;
    }
    let applied = &history[..history.partition_point(|event| event.seq <= checkpoint)];
    let mut index = applied
        .last()
        .filter(|event| event.seq == checkpoint)
        .and_then(|_| ReplacementIndex::new(applied, rotation.successors.len()));
    for (key, next) in &mut rotation.successors {
        next.replaced_by = index
            .as_mut()
            .and_then(|index| index.replacement(key, next.seq?, next.tmux_session.as_deref()?));
    }
}

struct ReplacementIndex<'a> {
    latest: HashMap<&'a str, &'a BindingEvent>,
    binds: HashMap<String, Vec<Bind<'a>>>,
}

impl<'a> ReplacementIndex<'a> {
    fn new(events: &'a [BindingEvent], successors: usize) -> Option<Self> {
        let mut settlements = HashMap::new();
        let mut latest = HashMap::new();
        for event in events {
            if !event.execution_nonce.trim().is_empty() {
                latest.insert(event.tmux_session.as_str(), event);
            }
            let pending = match &event.record {
                BindingRecord::Resolved { resolves_seq, .. } => Some(*resolves_seq),
                BindingRecord::Rejected { closes, .. } => *closes,
                _ => None,
            };
            if let Some(seq) = pending {
                settlements
                    .entry(seq)
                    .and_modify(|row| *row = None)
                    .or_insert(Some(event));
            }
        }
        let mut binds = HashMap::with_capacity(successors.min(events.len()));
        let mut previous = None;
        let mut key = String::new();
        for event in events {
            let matches = match &event.record {
                BindingRecord::Bound {
                    new: BindingTarget::Pending { .. },
                    ..
                } => std::slice::from_ref((*settlements.get(&event.seq)?)?),
                _ => &[],
            };
            if let Some((source, binder_seq)) = event.resolved_source(matches).ok()? {
                let identity = (
                    &source.session_id,
                    source.path.as_os_str(),
                    source.dev,
                    source.ino,
                );
                if previous != Some(identity) {
                    key = source_key(source);
                    previous = Some(identity);
                }
                binds
                    .entry(key.clone())
                    .or_insert_with(|| Vec::with_capacity(1))
                    .push(Bind {
                        seq: event.seq,
                        binder_seq,
                        pane: &event.tmux_session,
                        nonce: &event.execution_nonce,
                    });
            }
        }
        Some(Self { latest, binds })
    }

    fn replacement(&mut self, key: &str, seq: u64, pane: &str) -> Option<u64> {
        let now = *self.latest.get(pane)?;
        let last = last_bind(self.binds.remove(key)?.into_iter().map(Ok), seq, pane).ok()?;
        (superseded(&last, &now.tmux_session, &now.execution_nonce) == Some(true)
            && now.seq > last.binder_seq)
            .then_some(now.seq)
    }
}
