use chrono::{DateTime, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::restart_end::VerifiedEnd;
use crate::services::agent_protocol::choice::ChoiceRequest;
use crate::services::agent_protocol::claude_record::{ClaudeRecord, LocalCommand, OpenPrompts};
use crate::services::codex_tui::rollout_index::strict_parent_session;
use crate::services::tui_o::shadow::capture::{
    Fingerprint, SourceCapture, observation::ObservationCapture,
};
use crate::services::tui_o::shadow::identity::{self, RecordFact, UnitContent, classify, row_key};
use crate::services::tui_o::shadow::seal::{TurnEvent, TurnTracker};
use crate::services::tui_o::shadow::{
    CaptureOutcome, CaptureSource, CapturedRecord, ShadowProvider, SourceBinding,
};
use crate::services::tui_o::store::restart_end::{self, Appended, RestartEnd};

pub mod native;
mod queued;

fn dequeue_text(value: &Value) -> Option<String> {
    if identity::record_is_compact_summary(value) || identity::claude_turn_end(value) {
        return None;
    }
    native::receipt_body(value).map(|(_, _, body)| body)
}

pub use native::{QueueRecord, classify as classify_queued_record};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnState {
    Unknown,
    Open { native_turn_id: Option<String> },
    Idle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelFact {
    pub binding: SourceBinding,
    pub through: u64,
    pub state: TurnState,
    pub local: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Ordered {
    Opened {
        range: (u64, u64),
        native_turn_id: Option<String>,
    },
    Closed {
        range: (u64, u64),
        native_turn_id: Option<String>,
        aborted: bool,
    },
    Input {
        range: (u64, u64),
        record_key: Option<String>,
        record: Value,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resume {
    typing: DisplayFacts,
    pub after: u64,
    pub carried: TurnState,
    pub open_after: Option<u64>,
    pub question_pending: Option<(String, bool, Option<ChoiceRequest>)>,
}

pub struct PreparedPhysicalEnd {
    end: RestartEnd,
    snapshot: Fingerprint,
    was_open: bool,
}

impl PreparedPhysicalEnd {
    pub fn end(&self) -> &RestartEnd {
        &self.end
    }

    pub fn verified(&self, previous: u64) -> Result<VerifiedEnd, String> {
        super::restart_end::verified_observed(self.end.clone(), previous, &self.snapshot)
    }

    pub fn publish(self, root: &std::path::Path) -> Result<Appended, String> {
        restart_end::append_observed(root, &self.end, Some(&self.snapshot))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayFacts {
    pub turn: crate::services::tui_o::turn_mode::TurnTyping,
    pub started: Option<i64>,
    activity: Option<DateTime<Utc>>,
    compact: Option<String>,
}

impl DisplayFacts {
    fn begin(&mut self, at: u64, time: Option<DateTime<Utc>>) {
        self.turn.begin(at);
        self.started = time.map(|t| t.timestamp_millis());
        self.activity = time;
        self.compact = None;
    }
}

pub struct InputFacts {
    pub typing: DisplayFacts,
    binding: SourceBinding,
    capture: Capture,
    boundaries: Vec<Boundary>,
    local_command: LocalCommand,
    tracker: TurnTracker,
    prompts: OpenPrompts,
    state: TurnState,
    halted: Option<String>,
    events: Vec<Ordered>,
    saw_turn_evidence: bool,
    resume: Option<Resume>,
    carried: TurnState,
    awaiting_boundary: bool,
    last_close_aborted: Option<bool>,
    last_closed_range: Option<((u64, u64), u64)>,
    open_range: Option<(u64, u64)>,
    pub last_closed_at: Option<DateTime<Utc>>,
    local: bool,
    compacting: Option<bool>,
    pub compact_ends: Vec<(u64, DateTime<Utc>, &'static str)>,
    pub question_pending: Option<(String, bool, Option<ChoiceRequest>)>,
    queued: queued::QueuedInputs,
    open_after: Option<u64>,
    assistant_only_from: Option<u64>,
    restart_ends: Vec<VerifiedEnd>,
    failed_openers: Vec<u64>,
    latest_prompt: Option<(u64, u64)>,
    failure: Option<(u64, u64)>,
    prefix: Option<Sha256>,
    prefix_through: u64,
    restart_stale: bool,
    physical_end_id: Option<String>,
    physical_snapshot: Option<Fingerprint>,
    #[cfg(all(any(test, feature = "test-support"), unix))]
    native_records: Option<Vec<native::Record>>,
}

impl InputFacts {
    pub fn open(binding: SourceBinding) -> Result<Self, String> {
        Self::open_at(binding, 0)
    }

    pub fn open_at(binding: SourceBinding, offset: u64) -> Result<Self, String> {
        Self::open_capture(binding, offset, false)
    }

    fn open_capture(
        binding: SourceBinding,
        offset: u64,
        observation: bool,
    ) -> Result<Self, String> {
        let child_path = binding
            .source
            .path
            .components()
            .any(|part| part.as_os_str() == "subagents");
        let child = match binding.provider {
            ShadowProvider::Claude => child_path,
            ShadowProvider::Codex => {
                strict_parent_session(&binding.source.path, &binding.source.session_id)
                    .map_err(|e| e.to_string())?;
                false
            }
        };
        if child {
            return Err("input facts require a parent transcript".into());
        }
        let capture = if observation {
            Capture::Observation(
                ObservationCapture::open(binding.source.clone(), offset)
                    .map_err(|e| e.to_string())?,
            )
        } else {
            Capture::Full(
                SourceCapture::open(binding.source.clone(), offset).map_err(|e| e.to_string())?,
            )
        };
        Ok(Self {
            binding,
            capture,
            typing: DisplayFacts::default(),
            boundaries: Vec::new(),
            local_command: LocalCommand::default(),
            tracker: TurnTracker::starting_at(offset),
            prompts: OpenPrompts::default(),
            state: TurnState::Unknown,
            halted: None,
            events: Vec::new(),
            saw_turn_evidence: false,
            resume: None,
            carried: TurnState::Unknown,
            awaiting_boundary: false,
            last_close_aborted: None,
            last_closed_range: None,
            open_range: None,
            last_closed_at: None,
            local: false,
            compacting: None,
            compact_ends: Vec::new(),
            question_pending: None,
            queued: queued::QueuedInputs::default(),
            open_after: None,
            assistant_only_from: None,
            restart_ends: Vec::new(),
            failed_openers: Vec::new(),
            latest_prompt: None,
            failure: None,
            prefix: (offset == 0).then(Sha256::new),
            prefix_through: offset,
            restart_stale: false,
            physical_end_id: None,
            physical_snapshot: None,
            #[cfg(all(any(test, feature = "test-support"), unix))]
            native_records: None,
        })
    }

    fn carrying(mut self, resume: &Resume) -> Self {
        self.awaiting_boundary = true;
        self.typing.clone_from(&resume.typing);
        self.carried = resume.carried.clone();
        self.open_after = resume.open_after;
        self.question_pending.clone_from(&resume.question_pending);
        self
    }

    pub fn resume(binding: SourceBinding, resume: &Resume) -> Result<Self, String> {
        Ok(Self::open_at(binding, resume.after)?.carrying(resume))
    }

    pub fn open_observation_at(binding: SourceBinding, offset: u64) -> Result<Self, String> {
        Self::open_capture(binding, offset, true)
    }
    pub fn resume_observation(binding: SourceBinding, resume: &Resume) -> Result<Self, String> {
        Ok(Self::open_observation_at(binding, resume.after)?.carrying(resume))
    }
    pub fn resume_observation_checked(&self) -> Result<Self, String> {
        let Capture::Observation(old) = &self.capture else {
            return Err("handoff requires an observation capture".into());
        };
        old.validate_handoff().map_err(|e| e.to_string())?;
        let resume = self.resume_point().ok_or("not a typed block")?;
        let mut next = Self::resume_observation(self.binding.clone(), resume)?;
        next.set_restart_ends(self.restart_ends.clone());
        next.failed_openers.clone_from(&self.failed_openers);
        next.latest_prompt = self.latest_prompt;
        old.validate_handoff().map_err(|e| e.to_string())?;
        Ok(next)
    }
    pub fn boundaries(&self) -> &[Boundary] {
        &self.boundaries
    }
    pub fn observation_progress(&self) -> (u64, u64) {
        match &self.capture {
            Capture::Full(c) => (c.read_through(), c.read_through()),
            Capture::Observation(c) => (c.read_through(), c.forward_bytes()),
        }
    }
    pub fn source_len(&self) -> Result<u64, String> {
        self.capture.file_len().map_err(|e| e.to_string())
    }
    pub fn poll_observation_until(
        &mut self,
        max: u64,
        end: u64,
        budget: u64,
    ) -> Result<ChannelFact, String> {
        if !matches!(self.capture, Capture::Observation(_)) {
            return Err("bounded poll requires an observation capture".into());
        }
        self.poll_limited(max, Some((end, budget)))
    }

    pub fn resume_point(&self) -> Option<&Resume> {
        self.resume.as_ref()
    }

    pub fn saw_turn_evidence(&self) -> bool {
        self.saw_turn_evidence
    }

    pub fn awaiting_boundary(&self) -> bool {
        self.awaiting_boundary
    }

    pub fn last_close_aborted(&self) -> Option<bool> {
        self.last_close_aborted
    }

    pub fn last_closed_range(&self) -> Option<((u64, u64), u64)> {
        self.last_closed_range
    }

    pub fn pending_receipt(&self) -> bool {
        self.queued.owed() > 0
    }

    pub fn owed_inputs(&self) -> usize {
        self.queued.owed()
    }

    pub fn binding(&self) -> &SourceBinding {
        &self.binding
    }

    pub fn set_restart_ends(&mut self, ends: Vec<VerifiedEnd>) {
        let (failed, mut ends): (Vec<_>, Vec<_>) =
            ends.into_iter().partition(|end| end.failure.is_some());
        self.failed_openers = failed.iter().map(|end| end.cutoff).collect();
        ends.sort_by(|a, b| {
            (a.cutoff, a.open_after, &a.end_id).cmp(&(b.cutoff, b.open_after, &b.end_id))
        });
        self.restart_ends = ends;
        self.restart_stale = false;
    }

    pub fn restart_needs_reload(&self) -> bool {
        self.restart_stale
    }

    pub fn restart_ended(&self) -> bool {
        self.physical_end_id.is_some() && self.state == TurnState::Idle
    }

    pub fn restart_proof_current(&self) -> bool {
        match (
            &self.physical_snapshot,
            Fingerprint::path(&self.binding.source),
        ) {
            (Some(kept), Ok(now)) => kept == &now,
            _ => false,
        }
    }

    pub fn restart_proof_grew(&self) -> bool {
        self.physical_snapshot.as_ref().is_some_and(|kept| {
            Fingerprint::path(&self.binding.source)
                .is_ok_and(|now| (now.dev, now.ino) == (kept.dev, kept.ino) && now.len > kept.len)
        })
    }

    pub fn renew_restart_proof(&mut self) -> bool {
        let Some(index) = self
            .restart_ends
            .iter()
            .position(|end| Some(&end.end_id) == self.physical_end_id.as_ref())
        else {
            return false;
        };
        let Some(renewed) = self.restart_ends[index].renewed() else {
            return false;
        };
        self.physical_snapshot = renewed.native_snapshot().cloned();
        self.restart_ends[index] = renewed;
        self.physical_snapshot.is_some()
    }

    fn apply_restart_ends(&mut self, boundary: u64, snapshot: Option<&Fingerprint>) {
        if self.restart_stale {
            return;
        }
        let Some(native_turn_id) = self.open_turn() else {
            return;
        };
        let proof = self
            .restart_ends
            .iter()
            .find(|end| {
                end.channel == self.binding.channel_id
                    && end.provider == self.binding.provider
                    && end.source == self.binding.source
                    && end.cutoff == boundary
                    && Some(end.open_after) == self.open_after
                    && end.open_after <= end.cutoff
                    && end.native_turn_id.as_ref() == native_turn_id
                    && self.prefix_through == boundary
            })
            .map(|end| {
                (
                    end.native_current(&self.binding.source),
                    end.accepts_prefix(self.prefix.as_ref(), &self.binding.source),
                    end.end_id.clone(),
                )
            });
        let Some((current, prefix, end_id)) = proof else {
            return;
        };
        if !current {
            self.restart_stale = true;
            return;
        }
        if prefix && snapshot.is_some() {
            self.tracker = TurnTracker::starting_at(0);
            self.prompts = OpenPrompts::default();
            self.typing.turn.close();
            self.state = TurnState::Idle;
            self.carried = TurnState::Unknown;
            self.awaiting_boundary = false;
            self.open_after = None;
            self.last_closed_at = None;
            self.local = false;
            self.question_pending = None;
            self.last_close_aborted = None;
            self.last_closed_range = None;
            self.open_range = None;
            self.queued.closed();
            self.physical_end_id = Some(end_id);
            self.physical_snapshot = snapshot.cloned();
        }
    }

    pub fn events(&self) -> &[Ordered] {
        &self.events
    }

    pub fn caught_up(&self) -> Result<bool, String> {
        self.capture.caught_up().map_err(|e| e.to_string())
    }

    pub fn poll(&mut self, max_bytes: u64) -> Result<ChannelFact, String> {
        self.poll_limited(max_bytes, None)
    }

    fn poll_limited(
        &mut self,
        max_bytes: u64,
        end: Option<(u64, u64)>,
    ) -> Result<ChannelFact, String> {
        if let Some(error) = &self.halted {
            return Err(error.clone());
        }
        match self.poll_inner(max_bytes, end) {
            Ok(fact) => Ok(fact),
            Err(error) => {
                self.state = TurnState::Unknown;
                self.halted = Some(error.clone());
                Err(error)
            }
        }
    }

    pub fn typing_stopped(&self, nonce: &str, through: u64) -> bool {
        use crate::services::claude_tui::readiness::stopped_in;
        use crate::services::codex_tui::readiness::stop_hook_matches;
        let source = &self.binding.source;
        let Some(start) = self.typing.turn.active() else {
            return false;
        };
        match self.binding.provider {
            ShadowProvider::Claude => stopped_in(source, nonce, start - 1..through),
            ShadowProvider::Codex => self
                .open_turn()
                .flatten()
                .zip(self.typing.activity)
                .is_some_and(|(turn, at)| stop_hook_matches(&source.path, nonce, turn, Some(at))),
        }
    }

    pub fn open_window(&self) -> Option<(u64, Option<String>)> {
        Some((self.open_after?, self.open_turn()?.cloned()))
    }

    pub fn model_turn_open(&self) -> bool {
        !self.local && self.open_turn().is_some()
    }

    fn open_turn(&self) -> Option<Option<&String>> {
        match (&self.state, &self.carried) {
            (TurnState::Open { native_turn_id }, _) => Some(native_turn_id.as_ref()),
            (_, TurnState::Open { native_turn_id }) if self.awaiting_boundary => {
                Some(native_turn_id.as_ref())
            }
            _ => None,
        }
    }

    pub fn record_physical_end(
        self,
        root: &std::path::Path,
        end_id: String,
        event: &super::binding::BindingEvent,
    ) -> Result<bool, String> {
        let snapshot = Fingerprint::path(&self.binding.source).map_err(|(_, e)| e)?;
        let Some(prepared) = self.prepare_physical_end(end_id, event, &snapshot, None)? else {
            return Ok(false);
        };
        let was_open = prepared.was_open;
        prepared.publish(root).map(|_| was_open)
    }

    pub fn prepare_physical_end(
        mut self,
        end_id: String,
        event: &super::binding::BindingEvent,
        snapshot: &Fingerprint,
        assistant_only_from: Option<u64>,
    ) -> Result<Option<PreparedPhysicalEnd>, String> {
        self.assistant_only_from = assistant_only_from;
        self.read_through(snapshot.len)?;
        let mut opener = self.open_window();
        if self.capture.captured_through() != snapshot.len {
            let record = self.capture.take_tail(snapshot)?;
            self.fold(vec![record], Some(snapshot))?;
            opener = self.open_window().or(opener);
        }
        if assistant_only_from.is_some() && self.assistant_only_from.is_none() {
            return Ok(None);
        }
        let Capture::Full(capture) = &self.capture else {
            return Err("physical end requires full capture".into());
        };
        let prefix_hash = hex::encode(self.prefix.ok_or("incomplete physical prefix")?.finalize());
        if self.prefix_through != snapshot.len {
            return Err("incomplete physical prefix".into());
        }
        let Some((open_after, native_turn_id)) = opener else {
            return match capture
                .verify_eof(snapshot.len, &prefix_hash)
                .map_err(|e| e.to_string())?
                == *snapshot
            {
                true => Ok(None),
                false => Err("transcript changed during physical end".into()),
            };
        };
        let end = super::restart_end::scoped_end(
            &self.binding,
            event,
            end_id,
            (snapshot.len, prefix_hash),
            (open_after, native_turn_id),
        )?;
        Ok(Some(PreparedPhysicalEnd {
            end,
            snapshot: snapshot.clone(),
            was_open: matches!(self.state, TurnState::Open { .. }),
        }))
    }

    pub(super) fn read_through(&mut self, len: u64) -> Result<(), String> {
        while self.observation_progress().0 < len {
            let before = self.observation_progress().0;
            self.poll((8 * 1024 * 1024).min(len - before))?;
            if self.restart_stale || self.observation_progress().0 <= before {
                return Err("physical end changed during capture".into());
            }
        }
        Ok(())
    }

    pub(super) fn last_opener(&self) -> Option<(u64, u64)> {
        self.latest_prompt
    }

    pub(super) fn failure_recorded(&self, open_after: u64) -> bool {
        self.failed_openers.contains(&open_after)
    }

    fn close_failed(&mut self, superseded: bool) {
        let Some(range) = self.failure else {
            return;
        };
        let Some((_, native_turn_id)) = self.open_window().filter(|(open_after, _)| {
            superseded
                || self
                    .latest_prompt
                    .is_some_and(|(_, end)| end >= *open_after && self.failure_recorded(end))
        }) else {
            return;
        };
        self.mark(TurnState::Idle, range, native_turn_id, &Value::Null);
        self.tracker = TurnTracker::starting_at(0);
        self.prompts = OpenPrompts::default();
        self.local = false;
    }

    fn poll_inner(
        &mut self,
        max_bytes: u64,
        end: Option<(u64, u64)>,
    ) -> Result<ChannelFact, String> {
        self.events.clear();
        self.boundaries.clear();
        self.close_failed(false);
        if self.binding.provider == ShadowProvider::Codex {
            strict_parent_session(&self.binding.source.path, &self.binding.source.session_id)
                .map_err(|e| e.to_string())?;
        }
        let start = self.capture.captured_through();
        let read = self.observation_progress().0;
        let snapshot = if self.restart_ends.is_empty() {
            None
        } else {
            Some(Fingerprint::path(&self.binding.source).map_err(|(_, error)| error)?)
        };
        let boundary = self
            .restart_ends
            .iter()
            .filter(|e| {
                e.source == self.binding.source
                    && e.channel == self.binding.channel_id
                    && e.provider == self.binding.provider
            })
            .find(|e| {
                (e.cutoff > start
                    || (e.cutoff == start && Some(&e.end_id) != self.physical_end_id.as_ref()))
                    && (e.native_snapshot() != snapshot.as_ref()
                        || (e.tail.is_some() && e.cutoff > start))
            });
        let limit = boundary.map_or(max_bytes, |e| max_bytes.min(e.cutoff.saturating_sub(read)));
        let mut batch = match self.capture.poll(limit, end) {
            CaptureOutcome::Batch(batch) => batch,
            CaptureOutcome::Anomaly(anomaly) => return Err(anomaly.detail),
        };
        if let Some(e) = boundary {
            let through = self.observation_progress().0;
            if e.native_snapshot() != snapshot.as_ref() || !e.native_current(&self.binding.source) {
                self.restart_stale = true;
            } else if let Some(tail) = &e.tail
                && through == e.cutoff
                && batch.captured_through == tail.start
            {
                let record = self
                    .capture
                    .take_tail(snapshot.as_ref().ok_or("missing physical snapshot")?)?;
                if &record != tail.as_ref() {
                    return Err("restart bytes differ from verified range".into());
                }
                batch.records.push(record);
            }
        }
        self.fold(batch.records, snapshot.as_ref())?;
        let through = self.capture.captured_through();
        self.apply_restart_ends(through, snapshot.as_ref());
        let complete = self.caught_up()?;
        let state = if !complete && self.state == TurnState::Idle {
            TurnState::Unknown
        } else {
            self.state.clone()
        };
        Ok(ChannelFact {
            binding: self.binding.clone(),
            through,
            local: self.local && matches!(state, TurnState::Open { .. }),
            state,
        })
    }

    fn fold(
        &mut self,
        records: Vec<CapturedRecord>,
        snapshot: Option<&Fingerprint>,
    ) -> Result<(), String> {
        for record in records {
            self.apply_restart_ends(record.start, snapshot);
            if self.assistant_only_from.is_some_and(|start| {
                (record.start < start && start < record.end)
                    || (record.start == start && self.state != TurnState::Idle)
            }) {
                self.assistant_only_from = None;
            }
            record.hash_into(&mut self.prefix, &mut self.prefix_through);
            if record.line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let value: Value = match serde_json::from_slice(&record.line) {
                Ok(value) => value,
                Err(error) if record.physical() && error.is_eof() => continue,
                Err(error) => return Err(error.to_string()),
            };
            if value.get("isSidechain") == Some(&Value::Bool(true)) {
                return Err("sidechain record in parent transcript".into());
            }
            if ClaudeRecord::new(&value).root_prompt() {
                self.close_failed(true);
                self.latest_prompt = Some((record.start, record.end));
            }
            let row = row_key(&value);
            let was_open = matches!(self.state, TurnState::Open { .. });
            let range = (record.start, record.end);
            if value["type"] == "compacted" {
                self.compacting = self.compacting.map(|_| true);
            }
            let payload = &value["payload"];
            if payload["type"] == "user_message" || payload["item"]["type"] == "UserMessage" {
                self.compacting = None;
                self.question_pending = None;
            }
            #[cfg(all(any(test, feature = "test-support"), unix))]
            let event_start = self.events.len();
            let facts = scoped_facts(
                &self.binding,
                &self.state,
                &value,
                &mut self.local_command,
                &mut self.prompts,
                record.start == 0,
            )
            .0;
            if !facts.is_empty() {
                let session = &self.binding.source.session_id;
                self.failure = (ClaudeRecord::new(&value).failed_reply(session)).then_some(range);
            }
            if self.binding.provider == ShadowProvider::Codex
                && value["type"] == "response_item"
                && let Some(id) = payload["call_id"].as_str()
            {
                if payload["type"] == "function_call" && payload["name"] == "request_user_input" {
                    self.question_pending = payload["arguments"]
                        .as_str()
                        .and_then(|s| serde_json::from_str(s).ok())
                        .map(|ask| (id.into(), false, ChoiceRequest::single(&ask, "label")));
                } else if payload["type"] == "function_call_output" {
                    self.question_pending
                        .take_if(|(call, late, _)| !*late && call == id);
                }
            }
            use crate::services::codex_tui::busy_inject::{records_activity, user_input};
            let time = value["timestamp"]
                .as_str()
                .and_then(|s| s.parse::<DateTime<Utc>>().ok());
            if self.binding.provider == ShadowProvider::Codex
                && let Some(turn) = self.open_turn().flatten()
                && records_activity(&value, turn)
            {
                if user_input(&value).is_some() || payload["type"] == "user_message" {
                    self.typing.begin(range.0, time);
                } else {
                    self.typing.activity = time;
                }
            }
            if value["subtype"] == "local_command"
                && let Some(id) = self.typing.compact.as_deref()
                && !id.is_empty()
                && value["parentUuid"] == id
            {
                self.typing.turn.close();
            }
            let item = &payload["item"];
            for fact in facts {
                match &fact {
                    RecordFact::Prompt(..) | RecordFact::TurnStart(_) => {
                        self.question_pending = None
                    }
                    RecordFact::Unit(id, _, UnitContent::Payload(_))
                        if item["delivery"] == "async" && item.get("questions").is_some() =>
                    {
                        self.question_pending =
                            Some((id.clone(), true, ChoiceRequest::single(item, "")));
                    }
                    RecordFact::Idle(_) => {
                        self.question_pending.take_if(|q| !q.1);
                    }
                    _ => {}
                }
                if self
                    .assistant_only_from
                    .is_some_and(|start| start <= record.start)
                    && matches!(
                        fact,
                        RecordFact::Prompt(true, _)
                            | RecordFact::TurnStart(_)
                            | RecordFact::Idle(_)
                    )
                {
                    self.assistant_only_from = None;
                }
                self.saw_turn_evidence |= !matches!(fact, RecordFact::Prompt(false, _));
                if let (RecordFact::Idle(Some(close)), Some(open)) =
                    (&fact, self.open_turn().flatten())
                    && open != close
                {
                    continue;
                }
                if matches!(self.capture, Capture::Observation(_)) {
                    let boundary = match &fact {
                        RecordFact::TurnStart(id) => Some((BoundaryKind::Start, id)),
                        RecordFact::Idle(id) => Some((BoundaryKind::Close, id)),
                        _ => None,
                    };
                    if let Some((kind, id)) = boundary {
                        self.boundaries.push(Boundary {
                            kind,
                            native_turn_id: id.clone(),
                            range,
                        });
                    }
                }
                let local = match (self.binding.provider, &fact) {
                    (ShadowProvider::Codex, RecordFact::TurnStart(_)) => {
                        self.typing.begin(range.0, time);
                        None
                    }
                    (ShadowProvider::Claude, RecordFact::Prompt(true, text)) => {
                        self.typing.claude_prompt(text, &value, range.0, time)
                    }
                    _ => None,
                };
                if self.local
                    && self.local_command.pending()
                    && matches!(fact, RecordFact::Prompt(true, _))
                {
                    self.tracker = TurnTracker::starting_at(0);
                }
                let event = self.tracker.observe(&fact, row.as_ref());
                let (next, closed) = match event {
                    TurnEvent::Opened(id) => (
                        Some(TurnState::Open {
                            native_turn_id: Some(id),
                        }),
                        None,
                    ),
                    TurnEvent::Closed(id) => (Some(TurnState::Idle), Some(id)),
                    TurnEvent::StrayIdle | TurnEvent::EdgeTurn => (Some(TurnState::Idle), None),
                    TurnEvent::None => {
                        if let RecordFact::Blocked(reason) = &fact {
                            let carried = match self.awaiting_boundary {
                                true => self.carried.clone(),
                                false => self.state.clone(),
                            };
                            let after = record.end;
                            self.resume = Some(Resume {
                                typing: self.typing.clone(),
                                after,
                                carried,
                                open_after: self.open_after,
                                question_pending: self.question_pending.clone(),
                            });
                            return Err(reason.clone());
                        }
                        let anonymous_open = matches!(fact, RecordFact::TurnStart(_))
                            || (self.state == TurnState::Idle
                                && matches!(fact, RecordFact::Assistant))
                            || (row.is_none() && matches!(fact, RecordFact::Prompt(true, _)));
                        let next = if anonymous_open {
                            Some(TurnState::Open {
                                native_turn_id: None,
                            })
                        } else {
                            matches!(fact, RecordFact::Idle(_)).then_some(TurnState::Idle)
                        };
                        (next, None)
                    }
                };
                let opens = matches!(next, Some(TurnState::Open { .. }));
                let first = opens && self.open_turn().is_none();
                if let Some(next) = next {
                    self.mark(next, range, closed, &value);
                }
                let open = matches!(self.state, TurnState::Open { .. });
                let closing = self.compacting.filter(|_| was_open && !open && !self.local);
                self.compacting = match self.binding.provider {
                    ShadowProvider::Codex if matches!(fact, RecordFact::TurnStart(_)) => {
                        Some(false)
                    }
                    ShadowProvider::Codex => self.compacting.filter(|_| open),
                    ShadowProvider::Claude => (open
                        && matches!(local, Some(LocalRow::Compact(_)))
                        && (first || self.local || self.compacting.is_some()))
                    .then_some(false),
                };
                self.local = open
                    && match local {
                        Some(LocalRow::Compact(done)) => done && self.compacting.is_some(),
                        Some(LocalRow::Setting(s)) => (opens && s) || (!opens && self.local),
                        _ => false,
                    };
                let done = self.local && matches!(local, Some(LocalRow::Compact(true)));
                let end = closing.or(done.then_some(true)).map(|done| {
                    match (done, self.last_close_aborted) {
                        (true, _) => "압축을 마쳤어요.",
                        (_, Some(true)) => "압축이 취소됐어요.",
                        _ => "압축하지 못했어요.",
                    }
                });
                if let Some((at, end)) = time.zip(end) {
                    self.compact_ends.push((record.end, at, end));
                }
            }
            let open = matches!(self.state, TurnState::Open { .. });
            let provider = self.binding.provider;
            if provider == ShadowProvider::Claude {
                self.queued
                    .read(&value, open, open && !was_open, range, dequeue_text);
            }
            #[cfg(all(any(test, feature = "test-support"), unix))]
            if let Some(records) = &mut self.native_records
                && (classify_queued_record(&value).is_some()
                    || self.events.len() > event_start
                    || ClaudeRecord::new(&value).assistant_reply())
            {
                records.push(native::Record {
                    range,
                    value: value.clone(),
                    boundaries: self.events[event_start..].to_vec(),
                });
            }
            self.close_failed(false);
            if record.line.windows(9).any(|bytes| bytes == b"[adk:tok=") {
                self.events.push(Ordered::Input {
                    range,
                    record_key: row,
                    record: value,
                });
            }
        }
        Ok(())
    }

    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub fn observe_native(&mut self) -> Result<(), String> {
        if !matches!(&self.capture, Capture::Full(_))
            || self.capture.captured_through() != 0
            || self.prefix.is_none()
            || self.native_records.is_some()
        {
            return Err("native capture must start before the first record".into());
        }
        self.native_records = Some(Vec::new());
        Ok(())
    }

    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub fn native_evidence(
        &self,
        registrations: &[native::Registration],
    ) -> Result<Vec<native::Evidence>, String> {
        if !matches!(&self.capture, Capture::Full(_))
            || self.halted.is_some()
            || self.prefix.is_none()
        {
            return Err("native evidence requires an authenticated complete prefix".into());
        }
        native::fold(
            &self.binding,
            self.native_records
                .as_deref()
                .ok_or("native capture not enabled")?,
            registrations,
            self.observation_progress().0,
        )
    }

    fn mark(&mut self, next: TurnState, range: (u64, u64), closed: Option<String>, value: &Value) {
        self.physical_end_id = None;
        self.physical_snapshot = None;
        match &next {
            TurnState::Open { native_turn_id } => {
                self.open_range = Some(range);
                self.open_after = Some(range.1);
                self.events.push(Ordered::Opened {
                    range,
                    native_turn_id: native_turn_id.clone(),
                })
            }
            _ if self.state != TurnState::Idle => {
                self.typing.turn.close();
                self.open_after = None;
                let aborted = aborted(self.binding.provider, value);
                self.last_close_aborted = self.open_range.map(|_| aborted);
                self.last_closed_at = value["timestamp"].as_str().and_then(|s| s.parse().ok());
                self.last_closed_range = self.open_range.take().map(|open| (open, range.1));
                self.queued.closed();
                self.events.push(Ordered::Closed {
                    range,
                    native_turn_id: closed,
                    aborted,
                })
            }
            _ => {}
        }
        self.state = next;
        self.awaiting_boundary = false;
        self.carried = TurnState::Unknown;
    }
}

#[derive(Clone, Copy)]
enum LocalRow {
    Setting(bool),
    Compact(bool),
}

impl DisplayFacts {
    fn claude_prompt(
        &mut self,
        text: &str,
        row: &Value,
        at: u64,
        time: Option<DateTime<Utc>>,
    ) -> Option<LocalRow> {
        use crate::services::tui_prompt_control as control;
        let Some(command) = control::classify_local_only_slash_control(text) else {
            if ClaudeRecord::new(row).root_prompt() {
                self.begin(at, time);
            }
            return None;
        };
        Some(match command.kind.as_str() {
            "/compact" => {
                let done = control::normalize_local_control_prompt(text)
                    .0
                    .starts_with("<local-command-stdout>");
                if done && self.compact.is_some() {
                    self.turn.close();
                } else if !done && self.turn.active().is_none() {
                    self.begin(at, time);
                    self.compact = Some(row["uuid"].as_str().unwrap_or_default().into());
                }
                LocalRow::Compact(done)
            }
            "slash" => LocalRow::Compact(false),
            "local-command-stdout" => LocalRow::Setting(false),
            kind if control::OBSERVATION_ONLY_LOCAL_SLASH_COMMANDS.contains(&kind) => {
                LocalRow::Setting(true)
            }
            _ => return None,
        })
    }
}

fn scoped_facts(
    binding: &SourceBinding,
    state: &TurnState,
    value: &Value,
    command: &mut LocalCommand,
    prompts: &mut OpenPrompts,
    first: bool,
) -> (Vec<RecordFact>, Option<String>) {
    if binding.provider == ShadowProvider::Claude {
        let row = ClaudeRecord::new(value);
        let local = command.observe(value, first);
        if row.continuing_stop_summary() {
            return (Vec::new(), None);
        }
        let session = binding.source.session_id.as_str();
        if row.session_id().is_some_and(|id| id != session) {
            return (classify(binding.provider, value), None);
        }
        if local {
            if first {
                return (vec![RecordFact::Idle(None)], None);
            }
            if let TurnState::Open {
                native_turn_id: Some(open),
            } = state
                && value["parentUuid"] == open.as_str()
            {
                *prompts = OpenPrompts::default();
                return (vec![RecordFact::Idle(Some(open.clone()))], None);
            }
        }
        if let Some(target) = prompts.refused(row) {
            return match prompts.first() {
                Some(next) => (vec![RecordFact::TurnStart(Some(next.into()))], Some(target)),
                None => (vec![RecordFact::Idle(Some(target))], None),
            };
        }
    }
    (classify(binding.provider, value), None)
}

fn aborted(provider: ShadowProvider, value: &Value) -> bool {
    let canceled = value["content"].to_string().contains("Compaction canceled");
    canceled
        || match provider {
            ShadowProvider::Claude => value["type"] == "user" || ClaudeRecord::new(value).refusal(),
            ShadowProvider::Codex => {
                value["type"] == "event_msg" && value["payload"]["type"] == "turn_aborted"
            }
        }
}

#[cfg(test)]
mod receipt_tests;
#[cfg(test)]
mod resume_tests;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundaryKind {
    Start,
    Close,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Boundary {
    pub kind: BoundaryKind,
    pub native_turn_id: Option<String>,
    pub range: (u64, u64),
}

enum Capture {
    Full(SourceCapture),
    Observation(ObservationCapture),
}
impl Capture {
    fn take_tail(&mut self, snapshot: &Fingerprint) -> Result<CapturedRecord, String> {
        match self {
            Self::Full(c) => c.take_tail(snapshot),
            Self::Observation(c) => c.take_tail(snapshot),
        }
        .map_err(|e| e.to_string())
    }
    fn captured_through(&self) -> u64 {
        match self {
            Self::Full(c) => c.captured_through(),
            Self::Observation(c) => c.captured_through(),
        }
    }
    fn file_len(&self) -> std::io::Result<u64> {
        match self {
            Self::Full(c) => c.file_len(),
            Self::Observation(c) => c.file_len(),
        }
    }
    fn caught_up(&self) -> std::io::Result<bool> {
        match self {
            Self::Full(c) => Ok(c.captured_through() == c.file_len()?),
            Self::Observation(c) => c.caught_up(),
        }
    }
    fn poll(&mut self, max: u64, end: Option<(u64, u64)>) -> CaptureOutcome {
        match self {
            Self::Full(c) => c.poll(max),
            Self::Observation(c) => match end {
                Some((end, budget)) => c.poll_until(max, end, budget),
                None => c.poll(max),
            },
        }
    }
}
