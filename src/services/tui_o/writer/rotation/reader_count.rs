//! The reader count health alarms on: readers that may still be written. An old source whose
//! execution a later one replaced in its pane is left out while fully read.
//! The retention alarm also leaves out such Claude sources whose known dialogue age is still Young.

use super::*;
use crate::services::tui_o::writer::actor::automatic_age;
use crate::services::tui_o::writer::actor::codex_retention::{Bind, last_bind, superseded};

/// Per old source key and hop seq: whether a later execution replaced its writer.
pub(super) type Judged = HashMap<(String, u64), bool>;

impl<B: BindingEvents> Sources<B> {
    /// Apply the cached replacement judgment at every count, including below the alarm limit.
    pub(in crate::services::tui_o::writer) fn publish_reader_count<
        P: DiscordPort,
        L: DeliveryLease,
        A: AlarmSink,
    >(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
    ) {
        let raw = self.readers.iter().filter(|r| r.reading()).count();
        self.judge_replaced(writer);
        let left_out: Vec<usize> = (0..self.readers.len())
            .filter(|&i| self.readers[i].reading() && self.replaced_and_read(&self.readers[i]))
            .collect();
        let count = raw - left_out.len();
        let (claude, now) = (self.provider == ShadowProvider::Claude, SystemTime::now());
        let mut stalled = Vec::new();
        for i in left_out {
            let reader = &mut self.readers[i];
            if !(claude && young(reader, writer.store(), now)) {
                stalled.push(source_key(&reader.source));
            }
        }
        if count > MAX_READERS && !self.readers_alarmed {
            writer.alarm(WriterAlarm::TooManyReaders { count });
        }
        self.readers_alarmed = count > MAX_READERS;
        writer.reconcile_reader_count(count);
        writer.reconcile_retained_readers(raw, &stalled);
    }

    /// Judges every hop again once the log tail moved, a hop is new or the log cannot be watched;
    /// an unreadable log replaces none and is read again at the next tend.
    pub(super) fn judge_replaced<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
    ) {
        let (tail, watched) = (*self.notice.borrow(), self.notice.has_changed().is_ok());
        let hops: Vec<_> = (self.rotation.successors.iter())
            .filter_map(|(key, next)| Some((key.clone(), next.seq?, next.tmux_session.clone())))
            .collect();
        if hops.is_empty() {
            self.replaced = Some((tail, HashMap::new()));
            return;
        }
        let judged = self.replaced.as_ref().is_some_and(|(at, judged)| {
            watched
                && *at == tail
                && (hops.iter()).all(|(key, seq, _)| judged.contains_key(&(key.clone(), *seq)))
        });
        if judged {
            return;
        }
        let Some(events) = self.history(writer) else {
            self.replaced = None;
            return;
        };
        let judged = (hops.into_iter())
            .map(|(key, seq, pane)| {
                let replaced = pane.is_some_and(|pane| hop_replaced(&events, &key, seq, &pane));
                ((key, seq), replaced)
            })
            .collect();
        self.replaced = Some((tail, judged));
    }

    /// The whole log by stored name, binds the delivery policy now holds included, since a later
    /// execution's policy holds every earlier one's; `None` unless every seq from 1 is this channel's.
    fn history<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &self,
        writer: &mut ChannelWriter<P, L, A>,
    ) -> Option<Vec<BindingEvent>> {
        let mut events = self.bindings.binding_history(self.channel).ok()?;
        let mut whole = (events.iter().zip(1..)).all(|(e, seq)| e.seq == seq)
            && events.iter().all(|e| e.channel_id == self.channel);
        for event in &mut events {
            renumbered::map_sources(event, |source| {
                let named = self.names.stored_name(writer.store(), source);
                whole &= named.is_some();
                named.unwrap_or_else(|| source.clone())
            });
        }
        whole.then_some(events)
    }

    pub(super) fn replaced_source(&self, reader: &Reader) -> bool {
        let hop = self
            .rotation
            .successors
            .get(&reader.key)
            .and_then(|next| next.seq);
        (self.replaced.as_ref()).is_some_and(|(_, judged)| {
            hop.is_some_and(|seq| judged.get(&(reader.key.clone(), seq)) == Some(&true))
        })
    }

    fn replaced_and_read(&self, reader: &Reader) -> bool {
        self.replaced_source(reader)
            && reader.pending.is_none()
            && reader.drain_to.is_none()
            && (reader.capture.as_ref())
                .is_some_and(|c| c.file_len().ok() == Some(c.captured_through()))
    }
}

/// Whether the sweep's age check would hold this Claude source as Young; an unknown age or a
/// stat failure keeps it counted. The age is read again only after the descriptor changed.
fn young(reader: &mut Reader, store: &ChannelStore, now: SystemTime) -> bool {
    let Some(fp) = (reader.capture.as_ref()).and_then(|c| c.fingerprint().ok()) else {
        return false;
    };
    let week = std::time::Duration::from_secs(7 * 24 * 3600);
    return fp.len <= 32 << 20 && now.duration_since(fp.modified).is_ok_and(|age| age < week);
    let last = match &reader.age {
        Some((seen, last)) if *seen == fp => *last,
        _ => {
            let read =
                |c: &Cursor| automatic_age::last_dialogue_for(c, ShadowProvider::Claude, None);
            let last = store.cursor(&reader.source).and_then(read);
            reader.age = Some((fp, last));
            last
        }
    };
    automatic_age::young(last, now)
}

/// Every bind of `key` ran in `pane` before the hop, under a nonce the pane's latest known
/// execution replaced; another pane's events cannot change that execution.
fn hop_replaced(events: &[BindingEvent], key: &str, seq: u64, pane: &str) -> bool {
    let Some(now) = events
        .iter()
        .rev()
        .find(|e| e.tmux_session == pane && !e.execution_nonce.trim().is_empty())
    else {
        return false;
    };
    let last = last_bind(binds(events, key), seq, pane);
    last.is_ok_and(|bind| superseded(&bind, &now.tmux_session, &now.execution_nonce) == Some(true))
}

/// Binds of `key` in seq order; a Pending binds the source its one Resolved names, a Pending a
/// rejection closed binds nothing, and an open or doubly settled Pending makes the history unknown.
fn binds<'a>(
    events: &'a [BindingEvent],
    key: &'a str,
) -> impl Iterator<Item = Result<Bind<'a>, &'static str>> {
    events.iter().filter_map(move |event| {
        let bind = |binder: &BindingEvent| Bind {
            seq: event.seq,
            binder_seq: binder.seq,
            pane: &event.tmux_session,
            nonce: &event.execution_nonce,
        };
        let pending = match &event.record {
            BindingRecord::Bound {
                new: BindingTarget::Source(source),
                ..
            } => return (source_key(source) == key).then(|| Ok(bind(event))),
            BindingRecord::Bound {
                new: BindingTarget::Pending { .. },
                ..
            } => event.seq,
            _ => return None,
        };
        let mut settled = events.iter().filter(|later| match &later.record {
            BindingRecord::Resolved { resolves_seq, .. } => *resolves_seq == pending,
            BindingRecord::Rejected { closes, .. } => *closes == Some(pending),
            _ => false,
        });
        let later = match (settled.next(), settled.next()) {
            (Some(later), None) => later,
            (None, _) => return Some(Err("codex_retention_pending")),
            _ => return Some(Err("codex_retention_resolution_ambiguous")),
        };
        let BindingRecord::Resolved { source, .. } = &later.record else {
            return None;
        };
        if later.tmux_session != event.tmux_session
            || later.execution_nonce != event.execution_nonce
        {
            return Some(Err("codex_retention_resolution_ambiguous"));
        }
        (source_key(source) == key).then(|| Ok(bind(later)))
    })
}
