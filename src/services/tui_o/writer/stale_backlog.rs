use std::collections::{HashMap, HashSet};
use std::ops::Range;

use super::binding::{BindingEvents, bound_source};
use super::pieces::PieceWork;
use super::reply_anchor::ReplyRef;
use super::suspension::Suspension;
use super::turn_summary::TURN_SUMMARY_SUFFIX;
use crate::services::tui_o::shadow::capture::{Fingerprint, observation::ObservationCapture};
use crate::services::tui_o::shadow::identity::{RecordFact, UnitContent, classify, row_key};
use crate::services::tui_o::shadow::{
    CaptureOutcome, CapturedRecord, MAX_READ_BYTES, ShadowProvider, SourceId, UnitKind,
};
use crate::services::tui_o::store::ChannelStore;
use crate::services::tui_o::store::ledger::SettledCoord;

pub(super) struct BootBacklog {
    provider: ShadowProvider,
    suspension: Suspension,
    scan: HashMap<SourceId, Scan>,
    closed_through: HashMap<SourceId, u64>,
    progress: [HashMap<String, Option<SettledCoord>>; 4],
}

#[derive(Default)]
struct Scan {
    native: Option<Fingerprint>,
    spool_through: u64,
    physical_ends: HashSet<u64>,
    through: Option<u64>,
    open: Option<(u64, Option<String>)>,
    closed: Vec<Range<u64>>,
    progress: Vec<(ProgressKind, String, Range<u64>)>,
    first: Option<String>,
    answers: HashSet<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ProgressKind {
    Tool,
    Thinking,
    LegacyThinking,
    Footer,
}

impl Scan {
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
            if crate::services::tui_turn_state::claude_sidechain_record(value)
                || value["sessionId"]
                    .as_str()
                    .is_some_and(|session| session != source.session_id)
            {
                return;
            }
            if self
                .open
                .as_ref()
                .and_then(|(_, id)| id.as_deref())
                .is_some_and(|id| {
                    crate::services::tui_turn_state::TuiTurnState::claude_classifier_target(
                        value,
                        Some(&source.session_id),
                    ) == Some(id)
                })
            {
                return self.close(record.end, None);
            }
        }
        for fact in facts {
            match fact {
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
                    self.close(record.end, Some(record.start));
                }
                RecordFact::Unit(key, kind @ (UnitKind::Body | UnitKind::Tool), content) => {
                    if self.open.is_some() && self.first.is_none() {
                        self.first = Some(key.clone());
                    }
                    let kind = match (kind, content) {
                        (UnitKind::Tool, _) => ProgressKind::Tool,
                        (_, UnitContent::Thinking(_)) => {
                            if legacy_thinking {
                                ProgressKind::LegacyThinking
                            } else {
                                ProgressKind::Thinking
                            }
                        }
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

    fn close(&mut self, through: u64, terminal: Option<u64>) {
        if let Some((start, _)) = self.open.take() {
            self.closed.push(start..through);
            if let Some((first, terminal)) = self.first.take().zip(terminal) {
                self.progress
                    .push((ProgressKind::Footer, first, terminal..through));
            }
        }
    }

    fn abandon(&mut self) {
        self.open = None;
        self.first = None;
    }

    fn read_tail(
        &mut self,
        provider: ShadowProvider,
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
                let parsed = serde_json::from_slice(&record.line).ok().map(|value| {
                    let facts = classify(provider, &value);
                    (value, facts)
                });
                self.read(provider, source, &record, parsed.as_ref(), false);
            }
        }
        capture.validate_handoff().ok()
    }
}

fn contains(spans: &[Range<u64>], range: &Range<u64>) -> bool {
    let at = spans.partition_point(|span| span.end < range.end);
    range.start < range.end && spans.get(at).is_some_and(|span| span.start <= range.start)
}

fn allowed(
    provider: ShadowProvider,
    channel: u64,
    source: &SourceId,
    suspension: &Suspension,
) -> bool {
    !suspension.contains(source)
        && (provider != ShadowProvider::Codex
            || crate::services::tui_prompt_dedupe::codex_verified_o_source_allowed(channel, source))
}

impl BootBacklog {
    pub(super) fn new(
        store: &ChannelStore,
        provider: ShadowProvider,
        bindings: &impl BindingEvents,
        suspension: &Suspension,
    ) -> Self {
        let mut scan = HashMap::new();
        let channel = store.init().channel;
        if provider != ShadowProvider::Antigravity {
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
                            .filter(|event| {
                                event.channel_id == channel && event.provider == provider
                            })
                            .filter_map(bound_source)
                            .cloned(),
                    );
                }
            }
            for source in sources {
                if !allowed(provider, channel, &source, suspension) {
                    continue;
                }
                let cursor = store.cursor(&source);
                let native = (!cursor.is_some_and(|cursor| cursor.retired)
                    && std::fs::metadata(&source.path).is_ok_and(|meta| meta.is_file()))
                .then(|| Fingerprint::path(&source).ok())
                .flatten();
                scan.insert(
                    source,
                    Scan {
                        native,
                        spool_through: cursor.map_or(0, |cursor| cursor.captured_through),
                        ..Scan::default()
                    },
                );
            }
            for end in store.durable_restart_ends().unwrap_or_default() {
                if end.channel == channel
                    && end.provider == provider
                    && let Some(scan) = scan.get_mut(&end.source)
                {
                    scan.physical_ends.insert(end.cutoff);
                }
            }
        }
        Self {
            provider,
            suspension: suspension.clone(),
            scan,
            closed_through: HashMap::new(),
            progress: Default::default(),
        }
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
                identity_version < crate::services::tui_o::shadow::THINKING_LABEL_VERSION,
            );
        }
    }

    pub(super) fn physical_end(&mut self, source: &SourceId, cutoff: u64) {
        if let Some(scan) = self.scan.get_mut(source)
            && scan.through == Some(cutoff)
            && scan.physical_ends.remove(&cutoff)
        {
            scan.close(cutoff, None);
        }
    }

    pub(super) fn finish(&mut self, store: &ChannelStore) {
        let channel = store.init().channel;
        let mut answers = HashSet::new();
        for (source, mut scan) in self.scan.drain() {
            let Some(cursor) = store.cursor(&source) else {
                continue;
            };
            if !allowed(self.provider, channel, &source, &self.suspension) {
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
                let before = scan.closed.len();
                if scan
                    .read_tail(self.provider, &source, at, stamp.len)
                    .is_none()
                    || !unchanged(&stamp)
                {
                    scan.closed.truncate(before);
                }
            }
            answers.extend(scan.answers);
            scan.closed
                .sort_unstable_by_key(|span| (span.end, span.start));
            for (kind, key, range) in scan.progress {
                let candidate = contains(&scan.closed, &range)
                    .then(|| SettledCoord::new(source.clone(), range));
                self.progress[kind as usize]
                    .entry(key)
                    .and_modify(|recorded| {
                        if *recorded != candidate {
                            *recorded = None;
                        }
                    })
                    .or_insert(candidate);
            }
            if let Some(span) = scan.closed.last() {
                self.closed_through.insert(source, span.end);
            }
        }
        for key in answers {
            self.progress[ProgressKind::Thinking as usize].remove(&key);
            self.progress[ProgressKind::LegacyThinking as usize].remove(&key);
        }
    }

    fn evidence(&self, kind: ProgressKind, key: &str) -> Option<&SettledCoord> {
        self.progress[kind as usize]
            .get(key)?
            .as_ref()
            .filter(|proof| !self.suspension.contains(&proof.source))
    }

    pub(super) fn is_stale(&self, piece: &PieceWork, coord: Option<&SettledCoord>) -> bool {
        self.proves_stale(
            piece,
            coord,
            matches!(&piece.reply, Some(ReplyRef::Thinking(..))),
        )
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
            UnitKind::Body if thinking => self
                .evidence(ProgressKind::Thinking, &key.native_key)
                .or_else(|| self.evidence(ProgressKind::LegacyThinking, &key.native_key)),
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
