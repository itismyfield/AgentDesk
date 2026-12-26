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

impl<B: BindingEvents> Sources<B> {
    pub(in crate::services::tui_o::writer) fn publish_reader_count<
        P: DiscordPort,
        L: DeliveryLease,
        A: AlarmSink,
    >(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
    ) {
        let (mut raw, mut count, mut uncertain) = (0, 0, 0);
        let (claude, now) = (self.provider == ShadowProvider::Claude, SystemTime::now());
        let current = self.replacement_current();
        let limited_history = !current && self.checkpoint.is_some() && !self.replacement_complete;
        let mut stalled = Vec::new();
        let channel = self.channel;
        let bound = |reader: &&mut Reader| {
            reader.reading() && adopted::parent_of(channel, &reader.source).is_none()
        };
        for reader in self.readers.iter_mut().filter(bound) {
            raw += 1;
            let may_be_replaced = limited_history
                && self.rotation.successors.contains_key(&reader.key)
                || replaced(&self.rotation, reader);
            if self.checkpoint.is_none()
                || !may_be_replaced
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
            if !current {
                uncertain += 1;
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
        if count > MAX_READERS || count + uncertain <= MAX_READERS {
            if count > MAX_READERS && !self.readers_alarmed {
                writer.alarm(WriterAlarm::TooManyReaders {
                    count,
                    open: raw,
                    uncertain,
                });
            }
            self.readers_alarmed = count > MAX_READERS;
            writer.reconcile_reader_count(count);
        }
        if uncertain == 0 {
            writer.reconcile_retained_readers(raw, &stalled);
        }
    }

    pub(super) fn read_replacements(
        &self,
        writer: &mut ChannelWriter<impl DiscordPort, impl DeliveryLease, impl AlarmSink>,
        through: Option<u64>,
    ) -> Option<ReplacementHistory> {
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
    ) -> Result<Option<ReplacementHistory>, String> {
        let mut history = ReplacementHistory::new(self.bindings.binding_history(self.channel)?);
        let events = &mut history.events;
        if events.last().map_or(0, |event| event.seq) < through {
            return Err(format!("binding history ends before checkpoint {through}"));
        }
        let mut whole = (events.iter().zip(1..))
            .all(|(event, seq)| event.seq == seq && event.channel_id == self.channel);
        for event in events {
            renumbered::map_sources(event, |source| {
                let named = self.names.stored_name(store, source);
                whole &= named.is_some();
                named.unwrap_or_else(|| source.clone())
            });
        }
        Ok(whole.then_some(history))
    }

    pub(super) fn restore_reader_projection(&mut self, logged: Option<&Logged>) {
        let Some((checkpoint, (raw, named))) = self.checkpoint.zip(logged) else {
            return;
        };
        if self.rotation.successors.values().any(|next| {
            next.replaced_by.is_none()
                || (self.provider == ShadowProvider::Codex && next.proof.is_none())
        }) && raw.last().is_some_and(|row| row.seq >= checkpoint)
            && raw.iter().zip(1..).all(|(row, seq)| {
                row.seq == seq && row.channel_id == self.channel && row.provider == self.provider
            })
        {
            let dropped = superseded_pending(raw);
            let (complete, changed) =
                project_replacements(&mut self.rotation, named, checkpoint, &dropped);
            self.replacement_complete = complete;
            self.dirty |= changed;
        }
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

#[derive(Default)]
pub(in crate::services::tui_o::writer) struct ReplacementHistory {
    pub(super) events: Vec<BindingEvent>,
    dropped: HashMap<u64, u64>,
}

fn superseded_pending(events: &[BindingEvent]) -> HashMap<u64, u64> {
    let mut pending = HashMap::<_, Vec<&BindingEvent>>::new();
    let mut dropped = HashMap::new();
    for row in events {
        let BindingRecord::Bound { new, .. } = &row.record else {
            continue;
        };
        let waiting = pending.entry(row.tmux_session.as_str()).or_default();
        for event in waiting.extract_if(.., |event| row.supersedes_pending(event)) {
            dropped.insert(event.seq, row.seq);
        }
        if matches!(new, BindingTarget::Pending { .. }) {
            waiting.push(row);
        }
    }
    dropped
}

impl ReplacementHistory {
    pub(in crate::services::tui_o::writer) fn new(events: Vec<BindingEvent>) -> Self {
        Self {
            dropped: superseded_pending(&events),
            events,
        }
    }

    pub(in crate::services::tui_o::writer) fn project(
        &self,
        rotation: &mut Rotation,
        checkpoint: u64,
    ) -> bool {
        project_replacements(rotation, &self.events, checkpoint, &self.dropped).0
    }
}

fn project_replacements(
    rotation: &mut Rotation,
    history: &[BindingEvent],
    checkpoint: u64,
    dropped: &HashMap<u64, u64>,
) -> (bool, bool) {
    if rotation.successors.is_empty() {
        return (true, false);
    }
    let applied = &history[..history.partition_point(|event| event.seq <= checkpoint)];
    let index = applied
        .last()
        .filter(|event| event.seq == checkpoint)
        .and_then(|_| {
            ReplacementIndex::new(applied, rotation.successors.len(), dropped, checkpoint)
        });
    let complete = index.is_some();
    let mut changed = false;
    for (key, next) in &mut rotation.successors {
        let before = (next.replaced_by, next.proof);
        next.replaced_by = index
            .as_ref()
            .and_then(|index| index.replacement(key, next));
        changed |= before != (next.replaced_by, next.proof);
    }
    (complete, changed)
}

struct Bind<'a> {
    event: &'a BindingEvent,
    binder_seq: u64,
}

struct ReplacementIndex<'a> {
    latest: HashMap<&'a str, &'a BindingEvent>,
    binds: HashMap<String, Vec<Bind<'a>>>,
}

impl<'a> ReplacementIndex<'a> {
    fn new(
        events: &'a [BindingEvent],
        successors: usize,
        dropped: &HashMap<u64, u64>,
        checkpoint: u64,
    ) -> Option<Self> {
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
                } => match settlements.get(&event.seq) {
                    None if dropped
                        .get(&event.seq)
                        .is_some_and(|seq| *seq <= checkpoint) =>
                    {
                        continue;
                    }
                    settled => std::slice::from_ref((*settled?)?),
                },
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
                    .push(Bind { event, binder_seq });
            }
        }
        Some(Self { latest, binds })
    }

    fn replacement(&self, key: &str, next: &mut Successor) -> Option<u64> {
        let (seq, pane) = (next.seq?, next.tmux_session.as_deref()?);
        let now = *self.latest.get(pane)?;
        let binds = self.binds.get(key)?;
        let last = binds.last()?;
        if last.binder_seq >= seq
            || last.binder_seq >= now.seq
            || last.event.execution_nonce.trim().is_empty()
            || last.event.execution_nonce == now.execution_nonce
            || binds.iter().any(|bind| bind.event.tmux_session != pane)
        {
            return None;
        }
        #[cfg(unix)]
        if next.proof.is_none()
            && last.event.provider == ShadowProvider::Codex
            && let Some(targets) = self.binds.get(&source_key(&next.source))
            && let Some(hop) = targets.iter().find(|bind| bind.event.seq == seq)
            && let BindingRecord::Bound {
                old: Some(source), ..
            } = &hop.event.record
            && source_key(source) == key
            && hop.event.hosted_codex_relaunch_from(last.event)
        {
            next.proof = Some(seq);
        }
        Some(now.seq)
    }
}
