use std::collections::{HashMap, HashSet};
use std::ops::Range;

use super::binding::{BindingEvents, bound_source};
use super::deliver::StaleProgress;
use super::pieces::PieceWork;
use super::reply_anchor::ReplyRef;
use super::restart_end::{BacklogScan, BootBacklog, ProgressKind};
use super::suspension::Suspension;
use super::turn_summary::claude_resume_chrome_row;
use crate::services::tui_o::shadow::capture::{Fingerprint, observation::ObservationCapture};
use crate::services::tui_o::shadow::identity::{RecordFact, UnitContent, classify, row_key};
use crate::services::tui_o::shadow::{
    CaptureOutcome, CapturedRecord, IDENTITY_VERSION, MAX_READ_BYTES,
    SAFETY_REFUSAL_IDENTITY_VERSION, ShadowProvider, SourceId, THINKING_LABEL_VERSION,
    TURN_SUMMARY_SUFFIX, UnitKind,
};
use crate::services::tui_o::store::ChannelStore;
use crate::services::tui_o::store::ledger::SettledCoord;
use crate::services::tui_turn_state::{TuiTurnState, claude_sidechain_record};

impl BacklogScan {
    fn read(
        &mut self,
        provider: ShadowProvider,
        source: &SourceId,
        record: &CapturedRecord,
        parsed: Option<&(serde_json::Value, Vec<RecordFact>)>,
        identity_version: u32,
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
            let target = self
                .refusal_prompts
                .observe(value, expected, identity_version);
            let closed = if identity_version >= SAFETY_REFUSAL_IDENTITY_VERSION {
                target.is_some() && self.refusal_prompts.is_empty()
            } else {
                self.open
                    .as_ref()
                    .and_then(|(_, id)| id.as_deref())
                    .is_some_and(|open| {
                        TuiTurnState::claude_classifier_target(value, expected) == Some(open)
                    })
            };
            if closed {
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
                    self.close(record.end, Some(record.start));
                }
                RecordFact::Unit(_, _, UnitContent::Excluded("safety_classifier_refusal")) => {}
                RecordFact::Unit(key, kind @ (UnitKind::Body | UnitKind::Tool), content) => {
                    if self.open.is_some() && self.first.is_none() {
                        self.first = Some(key.clone());
                    }
                    let kind = match (kind, content) {
                        (UnitKind::Tool, _) => ProgressKind::Tool,
                        (_, UnitContent::Thinking(_))
                            if identity_version < THINKING_LABEL_VERSION =>
                        {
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
        self.refusal_prompts = Default::default();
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
                self.read(provider, source, &record, parsed.as_ref(), IDENTITY_VERSION);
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
                    BacklogScan {
                        native,
                        spool_through: cursor.map_or(0, |cursor| cursor.captured_through),
                        ..BacklogScan::default()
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
        Self { provider, scan }
    }

    #[cfg(unix)]
    pub(super) fn safety_floors(&self) -> HashMap<SourceId, u64> {
        self.scan
            .iter()
            .map(|(source, scan)| {
                let through = scan
                    .spool_through
                    .max(scan.native.as_ref().map_or(0, |stamp| stamp.len));
                (source.clone(), through)
            })
            .collect()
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
            scan.read(self.provider, source, record, parsed, identity_version);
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

    pub(super) fn finish(self, store: &ChannelStore, suspension: Suspension) -> StaleProgress {
        let mut result = StaleProgress {
            suspension,
            closed_through: HashMap::new(),
            progress: Default::default(),
        };
        let channel = store.init().channel;
        let mut answers = HashSet::new();
        for (source, mut scan) in self.scan {
            let Some(cursor) = store.cursor(&source) else {
                continue;
            };
            if !allowed(self.provider, channel, &source, &result.suspension) {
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
        result
    }
}

impl StaleProgress {
    fn evidence(&self, kind: ProgressKind, key: &str) -> Option<&SettledCoord> {
        self.progress[kind as usize]
            .get(key)?
            .as_ref()
            .filter(|proof| !self.suspension.contains(&proof.source))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::tui_o::shadow::identity::classify_with_version;
    use serde_json::json;

    #[test]
    fn refusal_preview_uses_spool_version_and_keeps_excluded_api_out_of_footer_anchor() {
        let provider = ShadowProvider::Claude;
        let version = SAFETY_REFUSAL_IDENTITY_VERSION;
        let source = SourceId {
            dev: 1,
            ino: 1,
            path: "root.jsonl".into(),
            session_id: "s".into(),
        };
        let prompt = |id| {
            json!({"type":"user","sessionId":"s","uuid":id,
            "message":{"role":"user","content":"prompt"}})
        };
        let refused = json!({"type":"system","subtype":"model_refusal_no_fallback",
            "sessionId":"s","refusedUserMessageUuid":"u1"});
        let api = json!({"type":"assistant","sessionId":"s","uuid":"api","isApiErrorMessage":true,
            "message":{"stop_reason":"refusal","content":[{"type":"text","text":"refusal"}]}});
        let response = json!({"type":"assistant","sessionId":"s","uuid":"reply","apiBlockIndex":0,
            "message":{"id":"reply","content":[{"type":"text","text":"reply"}]}});
        let end = json!({"type":"system","subtype":"turn_duration"});
        let scan = |rows: Vec<(u32, serde_json::Value)>| {
            let mut scan = BacklogScan::default();
            for (i, (version, value)) in rows.into_iter().enumerate() {
                let facts = classify_with_version(provider, &value, version);
                let record = CapturedRecord {
                    start: i as u64,
                    end: i as u64 + 1,
                    line: value.to_string().into_bytes(),
                };
                scan.read(provider, &source, &record, Some(&(value, facts)), version);
            }
            scan
        };

        let modern = scan(vec![
            (version - 1, prompt("u1")),
            (version, prompt("u2")),
            (version, refused.clone()),
            (version, api.clone()),
            (version, response),
            (version, end),
        ]);
        assert_eq!(modern.closed, [0..6]);
        assert!(!modern.answers.contains("api#safety_refusal_api"));
        assert!(matches!(
            modern.progress.as_slice(),
            [(ProgressKind::Footer, key, _)] if key == "reply:0"
        ));

        let legacy = scan(vec![
            (version - 1, prompt("u1")),
            (version - 1, refused),
            (version - 1, api),
        ]);
        assert_eq!(legacy.closed, [0..2]);
        assert_eq!(legacy.open, Some((2, Some("api".into()))));
        assert!(legacy.answers.contains("api"));
    }
}
