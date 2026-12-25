use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use chrono::{DateTime, Utc};

use super::binding::{BindingEvent, BindingEvents, bound_source};
use super::deliver::{ChannelWriter, StaleProgress};
use super::pieces::PieceWork;
use super::reply_anchor::ReplyRef;
use super::restart_end::{BacklogScan, BootBacklog, ProgressKind, Projection, verified_now};
use super::suspension::Suspension;
use super::turn_summary::{claude_resume_chrome_row, timestamp};
use super::{AlarmSink, DeliveryLease, DiscordPort, WriterAlarm};
use crate::services::agent_protocol::claude_record::ClaudeRecord;
use crate::services::session_host::adopted::parent_of;
use crate::services::tui_o::shadow::capture::{Fingerprint, observation::ObservationCapture};
use crate::services::tui_o::shadow::identity::{RecordFact, UnitContent, classify, row_key};
use crate::services::tui_o::shadow::{
    CaptureOutcome, CapturedRecord, MAX_READ_BYTES, ShadowProvider, SourceId,
    THINKING_LABEL_VERSION, TURN_SUMMARY_SUFFIX, UnitKey, UnitKind,
};
use crate::services::tui_o::store::ledger::{LedgerEntry, SettledCoord, exclusion_reason};
use crate::services::tui_o::store::spool::SpoolFrame;
use crate::services::tui_o::store::{ChannelStore, StoreError};
use crate::services::tui_turn_state::claude_sidechain_record;

impl BacklogScan {
    fn read(
        &mut self,
        provider: ShadowProvider,
        source: &SourceId,
        record: &CapturedRecord,
        parsed: Option<&(serde_json::Value, Vec<RecordFact>)>,
        legacy_thinking: bool,
    ) {
        if self.through.is_some_and(|through| through != record.start) {
            self.abandon();
        }
        self.through = Some(record.end);
        let Some((value, facts)) = parsed else {
            if !record.line.iter().all(u8::is_ascii_whitespace) {
                self.abandon();
            }
            return;
        };
        if provider == ShadowProvider::Claude {
            let expected = (!source.session_id.is_empty()).then_some(source.session_id.as_str());
            if claude_sidechain_record(value)
                || expected
                    .zip(value["sessionId"].as_str())
                    .is_some_and(|(a, b)| a != b)
            {
                return;
            }
            if let Some((_, Some(id))) = &self.open
                && ClaudeRecord::new(value).refuses(id, expected)
            {
                return self.close(record.end, None);
            }
        }
        for fact in facts {
            match fact {
                RecordFact::Assistant
                    if provider == ShadowProvider::Claude && claude_resume_chrome_row(value) => {}
                RecordFact::Prompt(true, _) | RecordFact::Assistant if self.open.is_none() => {
                    self.first = None;
                    self.open = Some((record.start, row_key(value)));
                }
                RecordFact::TurnStart(id) if self.open.as_ref().map(|(_, id)| id) != Some(id) => {
                    self.first = None;
                    self.open = Some((record.start, id.clone()));
                }
                RecordFact::Idle(close)
                    if close.as_ref().is_none_or(|id| {
                        self.open.as_ref().and_then(|(_, open)| open.as_ref()) == Some(id)
                    }) =>
                {
                    self.close(record.end, Some((record.start, timestamp(value))));
                }
                RecordFact::Unit(key, kind @ (UnitKind::Body | UnitKind::Tool), content) => {
                    if self.open.is_some() && self.first.is_none() {
                        self.first = Some(key.clone());
                    }
                    let kind = match (kind, content) {
                        (UnitKind::Tool, _) => ProgressKind::Tool,
                        (_, UnitContent::Thinking(_)) if legacy_thinking => {
                            ProgressKind::LegacyThinking
                        }
                        (_, UnitContent::Thinking(_)) => ProgressKind::Thinking,
                        _ => {
                            self.answers.insert(key.clone());
                            continue;
                        }
                    };
                    self.progress
                        .push((kind, key.clone(), record.start..record.end));
                }
                RecordFact::Blocked(_) => self.abandon(),
                _ => {}
            }
        }
    }

    fn close(&mut self, through: u64, terminal: Option<(u64, Option<DateTime<Utc>>)>) {
        if let Some((start, _)) = self.open.take() {
            self.closed.push(start..through);
            if let Some((first, (terminal, ended_at))) = self.first.take().zip(terminal) {
                self.last_footer = Some((ended_at, first.clone()));
                self.progress
                    .push((ProgressKind::Footer, first, terminal..through));
            }
        }
    }

    fn abandon(&mut self) {
        self.open = None;
        self.first = None;
    }

    fn read_line(
        &mut self,
        (channel, provider): (u64, ShadowProvider),
        source: &SourceId,
        record: &CapturedRecord,
        legacy_thinking: bool,
    ) {
        let parsed = serde_json::from_slice(&record.line).ok().map(|value| {
            let facts = classify(provider, &value);
            (value, facts)
        });
        let parsed = parsed.as_ref();
        self.read(provider, source, record, parsed, legacy_thinking);
        let ended = self
            .ends
            .end_after((channel, provider), source, record, parsed);
        if let Some(through) = ended {
            self.close(through, None);
        }
    }

    fn read_spool(
        &mut self,
        store: &mut ChannelStore,
        provider: ShadowProvider,
        source: &SourceId,
    ) -> Result<(), StoreError> {
        let scope = (store.init().channel, provider);
        store.for_each_frame(source, |frame, version| {
            if let SpoolFrame::Record(record) = frame {
                self.read_line(scope, source, &record, version < THINKING_LABEL_VERSION);
            }
        })
    }

    fn read_tail(
        &mut self,
        scope: (u64, ShadowProvider),
        source: &SourceId,
        at: u64,
        end: u64,
    ) -> Option<()> {
        let mut capture = ObservationCapture::open(source.clone(), at).ok()?;
        while capture.read_through() < end {
            let before = capture.read_through();
            let CaptureOutcome::Batch(batch) = capture.poll_until(MAX_READ_BYTES, end, u64::MAX)
            else {
                return None;
            };
            if capture.read_through() <= before {
                return None;
            }
            for record in batch.records {
                self.read_line(scope, source, &record, false);
            }
        }
        capture.validate_handoff().ok()
    }
}

fn contains(spans: &[Range<u64>], range: &Range<u64>) -> bool {
    let at = spans.partition_point(|span| span.end < range.end);
    range.start < range.end && spans.get(at).is_some_and(|span| span.start <= range.start)
}

impl BootBacklog {
    pub(super) fn new(
        store: &ChannelStore,
        provider: ShadowProvider,
        bindings: &impl BindingEvents,
        suspension: &Suspension,
    ) -> Self {
        let channel = store.init().channel;
        let mut sources: HashSet<_> = store
            .cursors()
            .map(|cursor| cursor.source.clone())
            .collect();
        if let Ok(checkpoint) = store.binding_checkpoint() {
            let floor = store.init().binding_floor(checkpoint).unwrap_or(0);
            if *bindings.subscribe(channel).borrow() > floor
                && let Ok(events) = bindings.binding_events_since(channel, floor)
            {
                sources.extend(
                    events
                        .iter()
                        .filter(|event| event.channel_id == channel && event.provider == provider)
                        .filter_map(bound_source)
                        .cloned(),
                );
            }
        }
        let history = bindings.binding_history(channel).unwrap_or_default();
        Self::over(store, provider, suspension, sources, &history)
    }

    fn over(
        store: &ChannelStore,
        provider: ShadowProvider,
        suspension: &Suspension,
        sources: HashSet<SourceId>,
        history: &[BindingEvent],
    ) -> Self {
        let mut scan = HashMap::new();
        for source in sources {
            if suspension.contains(&source) {
                continue;
            }
            let cursor = store.cursor(&source);
            let native = (!cursor.is_some_and(|cursor| cursor.retired)
                && std::fs::metadata(&source.path).is_ok_and(|meta| meta.is_file()))
            .then(|| Fingerprint::path(&source).ok())
            .flatten();
            scan.insert(
                source,
                BacklogScan {
                    native,
                    spool_through: cursor.map_or(0, |cursor| cursor.captured_through),
                    ..BacklogScan::default()
                },
            );
        }
        let bound = history
            .iter()
            .filter_map(|event| Some((bound_source(event)?.clone(), event.seq)));
        Self {
            provider,
            scan,
            bound_at: bound.collect(),
        }
    }

    fn released(
        store: &mut ChannelStore,
        provider: ShadowProvider,
        suspension: Suspension,
        history: &[BindingEvent],
        wanted: &dyn Fn(&SourceId) -> bool,
    ) -> Result<StaleProgress, WriterAlarm> {
        let ends = verified_now(store, provider, history)?;
        let attached = store.cursors().map(|cursor| cursor.source.clone());
        let attached = attached.collect();
        let mut backlog = Self::over(store, provider, &suspension, attached, history);
        backlog.scan.retain(|source, scan| {
            let unread = |stamp: &Fingerprint| stamp.len > scan.spool_through;
            wanted(source) || scan.native.as_ref().is_some_and(unread)
        });
        for (source, scan) in &mut backlog.scan {
            scan.ends = Projection::over(&ends, source);
            scan.read_spool(store, provider, source)
                .map_err(|error| WriterAlarm::Halted {
                    detail: format!("released backlog: {error:?}"),
                })?;
        }
        Ok(backlog.finish(store, suspension))
    }

    pub(super) fn observe(
        &mut self,
        source: &SourceId,
        record: &CapturedRecord,
        parsed: Option<&(serde_json::Value, Vec<RecordFact>)>,
        identity_version: u32,
    ) {
        if let Some(scan) = self.scan.get_mut(source)
            && record.end
                <= scan
                    .spool_through
                    .max(scan.native.as_ref().map_or(0, |stamp| stamp.len))
        {
            scan.read(
                self.provider,
                source,
                record,
                parsed,
                identity_version < THINKING_LABEL_VERSION,
            );
        }
    }

    pub(super) fn physical_end(&mut self, source: &SourceId, cutoff: u64) {
        if let Some(scan) = self.scan.get_mut(source)
            && scan.through == Some(cutoff)
        {
            scan.close(cutoff, None);
        }
    }

    pub(super) fn finish(self, store: &ChannelStore, suspension: Suspension) -> StaleProgress {
        let mut result = StaleProgress {
            suspension,
            closed_through: HashMap::new(),
            progress: Default::default(),
        };
        let mut answers = HashSet::new();
        let mut last_footer = None;
        for (source, mut scan) in self.scan {
            let Some(cursor) = store.cursor(&source) else {
                continue;
            };
            if result.suspension.contains(&source) {
                continue;
            }
            let at = cursor.captured_through;
            let unchanged = |snapshot: &Fingerprint| {
                Fingerprint::path(&source).is_ok_and(|current| {
                    current == *snapshot
                        || (current.dev, current.ino) == (snapshot.dev, snapshot.ino)
                            && current.len > snapshot.len
                })
            };
            if !cursor.retired
                && let Some(stamp) = scan.native.take()
                && stamp.len > at
                && unchanged(&stamp)
            {
                let before = (scan.closed.len(), scan.last_footer.clone());
                if scan
                    .read_tail(
                        (store.init().channel, self.provider),
                        &source,
                        at,
                        stamp.len,
                    )
                    .is_none()
                    || !unchanged(&stamp)
                {
                    scan.closed.truncate(before.0);
                    scan.last_footer = before.1;
                }
            }
            answers.extend(scan.answers);
            if parent_of(store.init().channel, &source).is_none() {
                let bound_at = self.bound_at.get(&source).copied().unwrap_or(0);
                last_footer = last_footer.max(scan.last_footer.map(|last| (bound_at, last)));
            }
            scan.closed
                .sort_unstable_by_key(|span| (span.end, span.start));
            for (kind, key, range) in scan.progress {
                let candidate = contains(&scan.closed, &range)
                    .then(|| SettledCoord::new(source.clone(), range));
                result.progress[kind as usize]
                    .entry(key)
                    .and_modify(|recorded| {
                        if *recorded != candidate {
                            *recorded = None;
                        }
                    })
                    .or_insert(candidate);
            }
            if let Some(span) = scan.closed.last() {
                result.closed_through.insert(source, span.end);
            }
        }
        for key in answers {
            result.progress[ProgressKind::Thinking as usize].remove(&key);
            result.progress[ProgressKind::LegacyThinking as usize].remove(&key);
        }
        if let Some((_, (_, first))) = last_footer {
            result.progress[ProgressKind::Footer as usize].remove(&first);
        }
        result
    }
}

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> ChannelWriter<P, L, A> {
    pub(super) fn judge_stale_with(&mut self, bindings: Arc<impl BindingEvents>) {
        self.stale_judge = Some(Box::new(move |store, provider, suspension, wanted| {
            let history = bindings
                .binding_history(store.init().channel)
                .map_err(|detail| WriterAlarm::Halted { detail })?;
            BootBacklog::released(store, provider, suspension, &history, wanted)
        }));
    }

    pub(super) fn released_backlog(
        &mut self,
        provider: ShadowProvider,
        wanted: &dyn Fn(&SourceId) -> bool,
    ) -> Option<StaleProgress> {
        let suspension = self.suspension.clone();
        let judge = self.stale_judge.take();
        let judged = match &judge {
            Some(judge) => judge(self.store(), provider, suspension, wanted),
            None => BootBacklog::released(self.store(), provider, suspension, &[], wanted),
        };
        self.stale_judge = judge;
        judged.map_err(|alarm| self.stop(alarm)).ok()
    }

    pub(super) fn exclude_ended_thought(&mut self, unit: &UnitKey) -> bool {
        if unit.kind != UnitKind::Body {
            return false;
        }
        let ended = self
            .released_backlog(unit.provider, &|_| true)
            .is_some_and(|stale| stale.thought(&unit.native_key).is_some());
        if ended {
            self.stale_backlog.get_or_insert_default();
            let _ = self.record(LedgerEntry::Excluded {
                unit_key: unit.clone(),
                reason: exclusion_reason::STALE_BACKLOG.into(),
                settled_coord: None,
            });
        }
        ended
    }
}

impl StaleProgress {
    pub(super) fn absorb(&mut self, prior: Self) {
        for (source, through) in prior.closed_through {
            let known = self.closed_through.entry(source).or_default();
            *known = through.max(*known);
        }
        for (current, prior) in self.progress.iter_mut().zip(prior.progress) {
            current.extend(prior.into_iter().filter(|(_, proof)| proof.is_some()));
        }
    }

    fn evidence(&self, kind: ProgressKind, key: &str) -> Option<&SettledCoord> {
        self.progress[kind as usize]
            .get(key)?
            .as_ref()
            .filter(|proof| !self.suspension.contains(&proof.source))
    }

    fn thought(&self, key: &str) -> Option<&SettledCoord> {
        self.evidence(ProgressKind::Thinking, key)
            .or_else(|| self.evidence(ProgressKind::LegacyThinking, key))
    }

    pub(super) fn is_stale(&self, piece: &PieceWork, coord: Option<&SettledCoord>) -> bool {
        let thinking = matches!(&piece.reply, Some(ReplyRef::Thinking(..)));
        self.proves_stale(piece, coord, thinking)
    }

    pub(super) fn is_stale_retry(&self, piece: &PieceWork) -> bool {
        self.proves_stale(piece, None, true)
    }

    fn proves_stale(
        &self,
        piece: &PieceWork,
        coord: Option<&SettledCoord>,
        thinking: bool,
    ) -> bool {
        let key = &piece.unit_key;
        if let Some(last) = key.card_last_member() {
            return self.evidence(ProgressKind::Tool, last).is_some_and(|last| {
                !piece.tool_card_members.is_empty()
                    && coord.is_none_or(|coord| coord.source == last.source)
                    && piece.tool_card_members.iter().all(|member| {
                        self.evidence(ProgressKind::Tool, member)
                            .is_some_and(|placed| placed.source == last.source)
                    })
            });
        }
        let expected = match key.kind {
            UnitKind::Body if thinking => self.thought(&key.native_key),
            UnitKind::Body if coord.is_some() => {
                self.evidence(ProgressKind::LegacyThinking, &key.native_key)
            }
            UnitKind::Tool => key
                .native_key
                .strip_suffix(TURN_SUMMARY_SUFFIX)
                .and_then(|first| self.evidence(ProgressKind::Footer, first)),
            _ => None,
        };
        expected.is_some_and(|expected| {
            let thinking = match &piece.reply {
                Some(ReplyRef::Thinking(at, _)) => at.as_ref().map(|at| (&at.source, &at.range)),
                _ => None,
            };
            thinking
                .or_else(|| coord.map(|coord| (&coord.source, &coord.range)))
                .is_none_or(|(source, range)| {
                    source == &expected.source && range == &expected.range
                })
        })
    }

    pub(super) fn caught_up(&self, store: &ChannelStore) -> bool {
        self.closed_through.iter().all(|(source, through)| {
            self.suspension.contains(source)
                || store
                    .cursor(source)
                    .is_none_or(|cursor| cursor.retired || cursor.captured_through >= *through)
        })
    }
}
