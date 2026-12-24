use super::{
    SessionTranscriptEvent, SessionTranscriptEventKind, WatcherToolState, format_tool_input,
};
use crate::domain::provider::ProviderKind;
use crate::services::claude_tui::transcript_tail::claude_transcript_line_timestamp;
use chrono::{DateTime, Utc};
use serde_json::Value;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

const MAX_AGENTS: usize = 64;
const MAX_ORIGIN_ID_BYTES: usize = 128;
const CHILD_READ_BYTES: u64 = 256 * 1024;
const TURN_CHILD_BYTES: u64 = 2 * 1024 * 1024;
const MAX_CHILD_TOOLS: usize = 512;

#[derive(Clone)]
pub(super) struct NativeRun {
    pub(super) started_at: Option<DateTime<Utc>>,
    claude: Option<Box<ClaudeTools>>,
}

impl NativeRun {
    fn codex(started_at: Option<DateTime<Utc>>) -> Self {
        Self {
            started_at,
            claude: None,
        }
    }

    fn offset_ms(&self, record: &Value) -> Option<i64> {
        offset_ms(self.started_at, record)
    }
}

fn offset_ms(start: Option<DateTime<Utc>>, record: &Value) -> Option<i64> {
    let start = start?;
    let called_at = claude_transcript_line_timestamp(record)?;
    (called_at >= start).then_some((called_at - start).num_milliseconds())
}

#[derive(Clone, Default)]
struct AgentCall {
    projected: bool,
    uuid: Option<String>,
    at: Option<DateTime<Utc>>,
    child: Option<String>,
    ambiguous: bool,
    usage: Option<(Option<u64>, Option<u64>)>,
    conflicting_usage: bool,
}

impl AgentCall {
    fn can_project(&self) -> bool {
        self.projected && !self.ambiguous
    }

    fn associate(&mut self, child: String) {
        if self.child.as_ref().is_some_and(|old| old != &child) {
            self.ambiguous = true;
        } else {
            self.child = Some(child);
        }
    }

    fn record_usage(&mut self, usage: (Option<u64>, Option<u64>)) {
        if usage != (None, None) {
            self.conflicting_usage |= self.usage.is_some_and(|old| old != usage);
            self.usage = Some(usage);
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct ToolMark {
    row: Option<String>,
    index: usize,
    at: Option<DateTime<Utc>>,
    name: Option<String>,
    origin: Option<String>,
    virtual_row: bool,
    measured: Option<(&'static str, u64)>,
    input_hash: Option<blake3::Hash>,
}

#[derive(Clone, Default)]
struct ToolEdge {
    mark: Option<ToolMark>,
    ambiguous: bool,
}

impl ToolEdge {
    fn observe(&mut self, mark: ToolMark) {
        if let Some(old) = &self.mark {
            self.ambiguous |= mark.row.is_none() || old != &mark;
        } else {
            self.mark = Some(mark);
        }
    }

    fn unique(&self) -> Option<&ToolMark> {
        self.mark.as_ref().filter(|_| !self.ambiguous)
    }
}

#[derive(Clone, Default)]
struct SpanTime {
    start: ToolEdge,
    finish: ToolEdge,
}

impl SpanTime {
    fn observe(&mut self, start: bool, mark: ToolMark) {
        if start {
            &mut self.start
        } else {
            &mut self.finish
        }
        .observe(mark);
    }

    fn elapsed(&self) -> Option<u64> {
        let (start, finish) = (self.start.unique()?, self.finish.unique()?);
        if finish
            .origin
            .as_ref()
            .is_some_and(|id| Some(id) != start.row.as_ref())
        {
            return None;
        }
        let measured = finish
            .measured
            .and_then(|(name, ms)| (start.name.as_deref() == Some(name)).then_some(ms));
        if start.virtual_row || finish.virtual_row {
            return measured;
        }
        measured.or_else(|| {
            (finish.at? - start.at?)
                .to_std()
                .ok()?
                .as_millis()
                .try_into()
                .ok()
        })
    }
}

fn measured_result(result: &Value) -> Option<(&'static str, u64)> {
    let ms = result["durationMs"].as_u64()?;
    if result["filenames"].is_array()
        && result["numFiles"].is_u64()
        && result["truncated"].is_boolean()
    {
        Some(("Glob", ms))
    } else if result["bytes"].is_u64()
        && result["code"].is_u64()
        && result["url"].is_string()
        && result["result"].is_string()
    {
        Some(("WebFetch", ms))
    } else {
        None
    }
}

fn tool_marks(record: &Value) -> impl Iterator<Item = (&str, bool, ToolMark)> {
    let singleton = record["type"] == "user"
        && blocks(record)
            .filter(|block| block["type"] == "tool_result")
            .take(2)
            .count()
            == 1;
    let row = tool_id(&record["uuid"]).filter(|id| id.len() <= MAX_ORIGIN_ID_BYTES);
    let at = claude_transcript_line_timestamp(record);
    blocks(record)
        .enumerate()
        .filter_map(move |(index, block)| {
            let (span, start) = match (record["type"].as_str()?, block["type"].as_str()?) {
                ("assistant", "tool_use") => (tool_id(&block["id"])?, true),
                ("user", "tool_result") => (tool_id(&block["tool_use_id"])?, false),
                _ => return None,
            };
            let origin = block
                .get("sourceToolAssistantUUID")
                .filter(|id| !id.is_null());
            let shared_origin = if singleton {
                record
                    .get("sourceToolAssistantUUID")
                    .filter(|id| !id.is_null())
            } else {
                None
            };
            if origin.zip(shared_origin).is_some_and(|(a, b)| a != b) {
                return None;
            }
            let origin = match origin.or(shared_origin) {
                Some(value) => Some(tool_id(value)?.to_owned()),
                None => None,
            };
            let aggregate = block
                .get("toolUseResult")
                .or_else(|| singleton.then(|| record.get("toolUseResult")).flatten());
            Some((
                span,
                start,
                ToolMark {
                    row: row.map(str::to_owned),
                    index,
                    at,
                    name: tool_id(&block["name"]).map(str::to_owned),
                    origin,
                    virtual_row: record["isVirtual"] == true,
                    measured: aggregate.and_then(measured_result),
                    input_hash: if start && row.is_some() {
                        let mut hash = blake3::Hasher::new();
                        serde_json::to_writer(&mut hash, &block["input"]).ok()?;
                        Some(hash.finalize())
                    } else {
                        None
                    },
                },
            ))
        })
}

#[derive(Clone, Default)]
struct ToolTimes(BTreeMap<String, SpanTime>);

impl ToolTimes {
    fn observe(&mut self, record: &Value) {
        for (span, start, mark) in tool_marks(record) {
            self.0
                .entry(span.to_owned())
                .or_default()
                .observe(start, mark);
        }
    }

    fn code_mode(&self, span: &str) -> bool {
        self.0
            .get(span)
            .and_then(|times| times.start.unique())
            .is_some_and(|mark| {
                !mark.virtual_row && matches!(mark.name.as_deref(), Some("REPL" | "Poll"))
            })
    }

    fn apply(&self, events: &mut [SessionTranscriptEvent]) {
        for event in events {
            if !matches!(event.tool_name.as_deref(), Some("Agent" | "Task"))
                && let Some(times) = event.span_id.as_ref().and_then(|span| self.0.get(span))
            {
                event.exec_ms = times.elapsed();
            }
        }
    }
}

#[derive(Clone)]
struct ClaudeTools {
    session: String,
    started_at: Option<DateTime<Utc>>,
    through: Option<DateTime<Utc>>,
    calls: BTreeMap<String, AgentCall>,
    other_origins: BTreeMap<String, Option<String>>,
    times: ToolTimes,
    inline: Vec<(Option<String>, SessionTranscriptEvent)>,
    inline_times: BTreeMap<(String, Option<String>, String), SpanTime>,
}

fn session_id(record: &Value) -> Option<&str> {
    record["sessionId"]
        .as_str()
        .or_else(|| record["session_id"].as_str())
}

fn child_id(record: &Value) -> Option<&str> {
    record["agentId"]
        .as_str()
        .or_else(|| record["agent_id"].as_str())
}

pub(super) fn tool_id(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|id| !id.trim().is_empty() && id.trim() == *id)
}

fn blocks(record: &Value) -> impl Iterator<Item = &Value> {
    record["message"]["content"]
        .as_array()
        .into_iter()
        .flatten()
}

fn tool_results(record: &Value) -> impl Iterator<Item = (&str, &Value)> {
    blocks(record).filter_map(|block| {
        (block["type"] == "tool_result").then_some(())?;
        Some((tool_id(&block["tool_use_id"])?, block))
    })
}

fn child_parent(record: &Value) -> Result<Option<&str>, ()> {
    let mut parents = ["parent_tool_use_id", "parentToolUseId", "parentToolUseID"]
        .into_iter()
        .filter_map(|key| record.get(key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let first = parents.next();
    parents
        .all(|id| Some(id) == first)
        .then_some(first)
        .ok_or(())
}

impl ClaudeTools {
    fn observe_call(&mut self, span: &str, record: &Value, agent: bool) -> bool {
        let row = tool_id(&record["uuid"]);
        if row.is_some()
            && self
                .times
                .0
                .get(span)
                .and_then(|clock| clock.start.unique())
                .is_some_and(|start| start.row.as_deref() == row)
            && ((agent
                && self
                    .calls
                    .get(span)
                    .is_some_and(|call| !call.ambiguous && call.uuid.as_deref() == row))
                || (!agent && self.other_origins.get(span).and_then(Option::as_deref) == row))
        {
            return false;
        }
        if let Some(existing) = self.calls.get_mut(span) {
            existing.ambiguous = true;
        } else if agent {
            let duplicate = self.other_origins.remove(span).is_some();
            self.calls.insert(
                span.into(),
                AgentCall {
                    projected: self.calls.len() < MAX_AGENTS,
                    uuid: tool_id(&record["uuid"]).map(str::to_owned),
                    at: claude_transcript_line_timestamp(record),
                    ambiguous: duplicate,
                    ..AgentCall::default()
                },
            );
        } else if let Some(origin) = self.other_origins.get_mut(span) {
            *origin = None;
        } else if span.len() <= MAX_ORIGIN_ID_BYTES {
            let origin = tool_id(&record["uuid"]).filter(|id| id.len() <= MAX_ORIGIN_ID_BYTES);
            self.other_origins
                .insert(span.to_owned(), origin.map(str::to_owned));
        }
        true
    }

    fn record_result_span<'a>(&self, record: &'a Value) -> Option<&'a str> {
        if !record["toolUseResult"].is_object() {
            return None;
        }
        let source = &record["sourceToolAssistantUUID"];
        let origin = if source.is_null() {
            None
        } else {
            Some(tool_id(source)?)
        };
        let mut owner = None;
        for (span, block) in tool_results(record) {
            if let Some(uuid) = origin {
                let block_uuid = tool_id(&block["sourceToolAssistantUUID"]);
                let call_uuid = match self.calls.get(span) {
                    Some(call) if !call.ambiguous => call.uuid.as_deref(),
                    None => self.other_origins.get(span).and_then(Option::as_deref),
                    _ => None,
                };
                match call_uuid {
                    Some(known) if known == uuid => {}
                    Some(_) if block_uuid != Some(uuid) => continue,
                    None if block_uuid.is_some_and(|other| other != uuid) => continue,
                    _ => return None,
                }
            }
            if owner.replace(span).is_some() {
                return None;
            }
        }
        owner
    }

    fn observe_results(
        &mut self,
        record: &Value,
        launch_scope: Option<(Option<&str>, Option<&str>)>,
    ) -> bool {
        use crate::services::claude_tui::activity::events::{
            agent_id_from_tool_use_result, tool_use_result_is_async_launch,
        };

        let shared = self.record_result_span(record);
        let mut matched = false;
        for (span, block) in tool_results(record) {
            let Some(call) = self.calls.get_mut(span) else {
                continue;
            };
            let origin = &block["sourceToolAssistantUUID"];
            if block["is_error"] == true
                || (!origin.is_null()
                    && call
                        .uuid
                        .as_deref()
                        .is_none_or(|uuid| origin.as_str() != Some(uuid)))
            {
                continue;
            }
            let aggregate = if block["toolUseResult"].is_object() {
                block
            } else if !call.ambiguous && shared == Some(span) {
                record
            } else {
                continue;
            };
            let child = agent_id_from_tool_use_result(aggregate);
            let launch = tool_use_result_is_async_launch(aggregate);
            if let Some((parent, agent)) = launch_scope
                && (!launch
                    || !call.can_project()
                    || call.uuid.as_deref().is_none_or(|uuid| {
                        origin.as_str().or_else(|| {
                            (shared == Some(span))
                                .then(|| record["sourceToolAssistantUUID"].as_str())
                                .flatten()
                        }) != Some(uuid)
                    })
                    || parent.is_some_and(|id| id != span)
                    || child.as_deref().is_none_or(|id| {
                        agent.is_some_and(|owner| owner != id)
                            || call.child.as_deref().is_some_and(|owner| owner != id)
                    }))
            {
                continue;
            }
            matched = true;
            if let Some(child) = child {
                call.associate(child);
            }
            let result = &aggregate["toolUseResult"];
            let usage = (
                result["totalDurationMs"].as_u64(),
                result["totalTokens"].as_u64(),
            );
            if !launch {
                call.record_usage(usage);
            }
        }
        matched
    }

    fn observe_notice(&mut self, record: &Value) {
        use crate::services::discord::subagent_events::{
            notice_is_waiting, notification_is_error, notification_is_terminal, task_notice,
        };

        let Some(note) = task_notice(record).filter(|note| {
            note.kind() == "subagent"
                && !notice_is_waiting(note)
                && note.status.as_deref().is_some_and(|status| {
                    notification_is_terminal(status) && !notification_is_error(status)
                })
        }) else {
            return;
        };
        let (span, child) = (note.tool_use_id.as_ref(), note.task_id.as_ref());
        let mut owners = self.calls.iter_mut().filter(|(id, call)| {
            let known = call.child.as_ref();
            child.is_some()
                && span.is_none_or(|span| span == *id)
                && (known == child || (known.is_none() && span.is_some()))
        });
        if let (Some((_, call)), None) = (owners.next(), owners.next()) {
            call.record_usage((
                note.duration_ms.and_then(|ms| ms.parse().ok()),
                note.subagent_tokens.and_then(|tokens| tokens.parse().ok()),
            ));
        }
    }

    fn child_tools<'a>(
        started_at: Option<DateTime<Utc>>,
        parent: &'a str,
        record: &'a Value,
        retain_input: bool,
    ) -> impl Iterator<Item = SessionTranscriptEvent> + 'a {
        blocks(record).filter_map(move |block| {
            (record["type"] == "assistant" && block["type"] == "tool_use").then_some(())?;
            let span = tool_id(&block["id"])?;
            let name = tool_id(&block["name"])?;
            let content = if retain_input {
                block.get("input").map(Value::to_string).unwrap_or_default()
            } else {
                String::new()
            };
            let summary = retain_input
                .then(|| format_tool_input(name, &content))
                .filter(|value| !value.is_empty());
            Some(SessionTranscriptEvent {
                tool_name: Some(name.to_owned()),
                summary,
                content,
                status: Some("running".into()),
                span_id: Some(span.to_owned()),
                parent_span_id: Some(parent.to_owned()),
                offset_ms: (record["isVirtual"] != true)
                    .then(|| offset_ms(started_at, record))
                    .flatten(),
                ..SessionTranscriptEvent::new(SessionTranscriptEventKind::ToolUse)
            })
        })
    }

    fn observe_mixed_results(&mut self, record: &Value, parent: Option<&str>) {
        if record["type"] != "user"
            || record["isSidechain"] == true
            || session_id(record) != Some(self.session.as_str())
        {
            return;
        }
        let from_root = self.observe_results(record, Some((parent, child_id(record))));
        if from_root {
            self.through = self.through.max(claude_transcript_line_timestamp(record));
        }
        for (span, _, mark) in tool_marks(record) {
            let direct = parent == Some(span) && child_id(record).is_none();
            if (from_root || direct)
                && let Some(origin) = mark.origin.as_deref()
                && self.other_origins.get(span).and_then(Option::as_deref) == Some(origin)
                && let Some(clock) = self.times.0.get_mut(span)
            {
                self.through = self.through.max(mark.at);
                clock.finish.observe(mark);
            }
        }
    }

    fn observe_record(&mut self, record: &Value) -> bool {
        if session_id(record).is_some_and(|session| session != self.session) {
            return true;
        }
        let progress = record["type"] == "progress" && record["data"]["type"] == "agent_progress";
        let parent = if progress || record["type"] == "assistant" || record["type"] == "user" {
            match child_parent(record) {
                Ok(parent) => parent,
                Err(()) => return true,
            }
        } else {
            None
        };
        if progress
            || parent.is_some()
            || record["isSidechain"] == true
            || child_id(record).is_some()
        {
            self.observe_mixed_results(record, parent);
            if let Some(parent) = parent
                && (self.calls.get(parent).is_some_and(AgentCall::can_project)
                    || (!progress
                        && record["isSidechain"] != true
                        && child_id(record).is_none()
                        && (self.times.code_mode(parent) || record["isVirtual"] == true)))
            {
                let row = if progress {
                    &record["data"]["message"]
                } else {
                    record
                };
                let mut ids = [record, &record["data"], row]
                    .into_iter()
                    .filter_map(child_id);
                let child = ids.next();
                if session_id(row).is_none_or(|session| session == self.session)
                    && ids.all(|id| Some(id) == child)
                    && matches!(row["type"].as_str(), Some("assistant" | "user"))
                    && child_parent(row).is_ok_and(|id| id.is_none_or(|id| id == parent))
                {
                    for (span, start, mark) in tool_marks(row) {
                        let key = (parent.to_owned(), child.map(str::to_owned), span.to_owned());
                        if self.inline_times.len() < MAX_CHILD_TOOLS
                            || self.inline_times.contains_key(&key)
                        {
                            self.inline_times
                                .entry(key)
                                .or_default()
                                .observe(start, mark);
                        }
                    }
                    let retain_input =
                        !progress && self.calls.get(parent).is_some_and(AgentCall::can_project);
                    for event in Self::child_tools(self.started_at, parent, row, retain_input) {
                        if self.inline.len() >= MAX_CHILD_TOOLS {
                            break;
                        }
                        if !self.inline.iter().any(|(id, old)| {
                            id.as_deref() == child
                                && old.span_id == event.span_id
                                && old.parent_span_id == event.parent_span_id
                        }) {
                            self.inline.push((child.map(str::to_owned), event));
                        }
                    }
                }
            }
            return true;
        }
        self.through = self.through.max(claude_transcript_line_timestamp(record));
        self.times.observe(record);
        if record["type"] == "user" {
            self.observe_results(record, None);
        }
        self.observe_notice(record);
        false
    }

    fn read_child(
        &self,
        transcript: &Path,
        parent: &str,
        call: &AgentCall,
        agent: &str,
        remaining: &mut u64,
    ) -> Option<Vec<SessionTranscriptEvent>> {
        let (launched, through) = (call.at?, self.through?);
        let path = child_path(transcript, agent)?;
        let file = open_child(&path)?;
        let initial = file.metadata().ok()?;
        let identity =
            crate::services::cluster::stream_relay::SourceFileIdentity::from_open_file(&file);
        let limit = initial.len().min(CHILD_READ_BYTES).min(*remaining);
        *remaining -= limit;
        let mut read = BufReader::new(file.take(limit));
        let mut events = Vec::new();
        let mut times = ToolTimes::default();
        let mut seen = BTreeSet::new();
        let mut first = true;
        let mut line = Vec::new();
        loop {
            line.clear();
            read.read_until(b'\n', &mut line).ok()?;
            if !line.ends_with(b"\n") {
                break;
            }
            let row: Value = serde_json::from_slice(&line).ok()?;
            let session = session_id(&row);
            if (first && session != Some(self.session.as_str()))
                || session.is_some_and(|id| id != self.session)
                || child_id(&row).is_some_and(|id| id != agent)
            {
                return None;
            }
            first = false;
            if (row["type"] == "assistant" || row["type"] == "user")
                && child_parent(&row).is_ok_and(|id| id.is_none_or(|span| span == parent))
                && claude_transcript_line_timestamp(&row)
                    .is_some_and(|at| (launched..=through).contains(&at))
            {
                times.observe(&row);
                let room = MAX_CHILD_TOOLS.saturating_sub(events.len());
                events.extend(
                    Self::child_tools(self.started_at, parent, &row, false)
                        .filter(|event| seen.insert(event.span_id.clone()))
                        .take(room),
                );
            }
        }
        times.apply(&mut events);
        let now = open_child(&path)?;
        let after = now.metadata().ok()?;
        let after_identity =
            crate::services::cluster::stream_relay::SourceFileIdentity::from_open_file(&now);
        (!first
            && identity == after_identity
            && after.len() >= initial.len()
            && (after.len() > initial.len()
                || after.modified().ok()? == initial.modified().ok()?))
        .then_some(events)
    }

    fn attach(mut self, transcript: &Path, events: &mut Vec<SessionTranscriptEvent>) {
        self.times.apply(events);
        if self.calls.is_empty() && self.inline.is_empty() {
            return;
        }
        let mut remaining = TURN_CHILD_BYTES;
        let mut agents = BTreeMap::new();
        for (parent, call) in &self.calls {
            if let Some(id) = call.child.as_deref() {
                agents
                    .entry(id)
                    .and_modify(|owner| *owner = None)
                    .or_insert(Some(parent.as_str()));
            }
        }
        let matches = |parent: &str, child: Option<&str>| {
            self.calls.get(parent).is_some_and(|call| {
                let known = call.child.as_deref();
                call.can_project()
                    && known.zip(child).is_none_or(|(a, b)| a == b)
                    && known
                        .or(child)
                        .is_none_or(|id| agents.get(id).is_none_or(|owner| *owner == Some(parent)))
            })
        };
        let occupied: BTreeSet<_> = events.iter().filter_map(|e| e.span_id.as_deref()).collect();
        let mut positions = BTreeMap::<String, usize>::new();
        let mut unique = Vec::<SessionTranscriptEvent>::new();
        let mut disagree = BTreeSet::new();
        let mut insert = |event: SessionTranscriptEvent| {
            let Some(span) = event
                .span_id
                .as_ref()
                .filter(|id| !occupied.contains(id.as_str()))
            else {
                return;
            };
            if let Some(&index) = positions.get(span) {
                let old = &mut unique[index];
                if old.parent_span_id != event.parent_span_id || old.tool_name != event.tool_name {
                    old.parent_span_id = None;
                }
                if old.exec_ms.zip(event.exec_ms).is_some_and(|(a, b)| a != b) {
                    disagree.insert(span.clone());
                }
                old.exec_ms = if disagree.contains(span) {
                    None
                } else {
                    old.exec_ms.or(event.exec_ms)
                };
            } else if unique.len() < MAX_CHILD_TOOLS {
                positions.insert(span.clone(), unique.len());
                unique.push(event);
            }
        };
        for (child, mut event) in std::mem::take(&mut self.inline) {
            if let (Some(parent), Some(span)) = (&event.parent_span_id, &event.span_id)
                && (matches(parent, child.as_deref())
                    || (child.is_none()
                        && self.times.code_mode(parent)
                        && !self.calls.contains_key(parent)))
            {
                if !matches!(event.tool_name.as_deref(), Some("Agent" | "Task"))
                    && let Some(mut times) =
                        self.inline_times
                            .remove(&(parent.clone(), child, span.clone()))
                {
                    if self.times.code_mode(parent)
                        && let Some(unscoped) = self
                            .times
                            .0
                            .get(span)
                            .filter(|root| root.start.mark.is_none())
                        && let Some(out) = unscoped.finish.unique()
                        && let Some(origin) = out.origin.as_ref()
                        && times.start.unique().and_then(|mark| mark.row.as_ref()) == Some(origin)
                    {
                        times.finish.observe(out.clone());
                    }
                    event.exec_ms = times.elapsed();
                }
                insert(event);
            }
        }
        for (parent, call) in &self.calls {
            if remaining == 0 {
                break;
            }
            if let Some(child) = call.child.as_deref()
                && matches(parent, Some(child))
                && let Some(found) =
                    self.read_child(transcript, parent, call, child, &mut remaining)
            {
                found.into_iter().for_each(&mut insert);
            }
        }
        let mut children = BTreeMap::<String, Vec<_>>::new();
        for child in unique {
            if let Some(parent) = &child.parent_span_id {
                children.entry(parent.clone()).or_default().push(child);
            }
        }
        for nested in children.values_mut() {
            nested.sort_by_key(|event| (event.offset_ms.is_none(), event.offset_ms));
        }
        for i in (0..events.len()).rev() {
            let event = &mut events[i];
            let Some(span) = event.span_id.as_deref() else {
                continue;
            };
            if matches!(event.tool_name.as_deref(), Some("Agent" | "Task"))
                && matches(span, None)
                && let Some(call) = self.calls.get(span)
                && !call.conflicting_usage
                && let Some((duration, tokens)) = call.usage
            {
                event.exec_ms = duration;
                event.tokens = tokens;
            }
            if let Some(nested) = children.remove(span) {
                drop(events.splice(i + 1..i + 1, nested));
            }
        }
    }
}

fn child_path(transcript: &Path, agent: &str) -> Option<PathBuf> {
    if agent.is_empty()
        || agent.len() > 128
        || !agent
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
    {
        return None;
    }
    let parent = transcript.parent()?.canonicalize().ok()?;
    Some(
        parent
            .join(transcript.file_stem()?)
            .join("subagents")
            .join(format!("agent-{agent}.jsonl")),
    )
}

fn open_child(path: &Path) -> Option<File> {
    if !path.symlink_metadata().ok()?.is_file() || path.canonicalize().ok()?.as_path() != path {
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

impl WatcherToolState {
    pub(in crate::services::discord) fn for_native_claude_run(
        started_at: Option<DateTime<Utc>>,
        session: &str,
    ) -> Self {
        let claude = ClaudeTools {
            session: session.to_owned(),
            started_at,
            through: None,
            calls: BTreeMap::new(),
            other_origins: BTreeMap::new(),
            times: ToolTimes::default(),
            inline: Vec::new(),
            inline_times: BTreeMap::new(),
        };
        Self {
            native_run: Some(NativeRun {
                started_at,
                claude: Some(Box::new(claude)),
            }),
            ..Self::new()
        }
    }

    pub(in crate::services::discord) fn for_native_codex_run(opener: Option<&Value>) -> Self {
        let mut tools = Self::new();
        tools.set_provider(&ProviderKind::Codex);
        if let Some(opener) = opener {
            tools.codex_rollout.decode(opener);
            tools.observe_native_codex_run(opener);
        }
        tools
    }

    pub(in crate::services::discord) fn observe_native_codex_head(
        &mut self,
        head: impl BufRead,
    ) -> Result<(), String> {
        for line in head.split(b'\n') {
            let line = line.map_err(|error| error.to_string())?;
            if let Ok(record) = serde_json::from_slice::<Value>(&line)
                && record["type"] == "turn_context"
            {
                self.codex_rollout.decode(&record);
            }
        }
        Ok(())
    }

    pub(super) fn observe_native_claude_record(&mut self, record: &Value) -> bool {
        self.native_run
            .as_mut()
            .and_then(|run| run.claude.as_mut())
            .is_some_and(|tools| tools.observe_record(record))
    }

    pub(in crate::services::discord) fn native_claude_through(&self) -> Option<DateTime<Utc>> {
        self.native_run.as_ref()?.claude.as_ref()?.through
    }

    pub(in crate::services::discord) fn attach_native_claude_tools(&mut self, transcript: &Path) {
        if let Some(tools) = self.native_run.as_mut().and_then(|run| run.claude.take()) {
            tools.attach(transcript, &mut self.transcript_events);
        }
    }

    pub(super) fn observe_native_codex_run(&mut self, record: &Value) {
        if self.native_run.is_none()
            && record["payload"]["type"] == "task_started"
            && self.codex_rollout.reading_started_turn()
        {
            self.native_run = Some(NativeRun::codex(claude_transcript_line_timestamp(record)));
        }
    }

    pub(super) fn native_codex_call_timestamp(&self, record: &Value) -> Value {
        if self.codex_rollout.reading_started_turn() {
            record["timestamp"].clone()
        } else {
            Value::Null
        }
    }

    pub(super) fn record_tool_use(&mut self, record: &Value, block: &Value) {
        let name = block.get("name").and_then(Value::as_str).unwrap_or("Tool");
        if let Some(tools) = self.native_run.as_mut().and_then(|run| run.claude.as_mut())
            && let Some(span) = tool_id(&block["id"])
            && !tools.observe_call(span, record, matches!(name, "Agent" | "Task"))
        {
            return;
        }
        self.any_tool_used = true;
        self.has_post_tool_text = false;
        let input = block.get("input").map(Value::to_string).unwrap_or_default();
        let summary = format_tool_input(name, &input);
        let display = if summary.is_empty() {
            format!("⚙ {name}")
        } else {
            let truncated: String = summary.chars().take(500).collect();
            format!("⚙ {name}: {truncated}")
        };
        self.set_current_tool_line(Some(display));

        let mut event = SessionTranscriptEvent {
            tool_name: Some(name.to_string()),
            summary: (!summary.is_empty()).then_some(summary),
            content: input,
            status: Some("running".to_string()),
            model: record["message"]["model"].as_str().map(str::to_owned),
            queued_ms: block["queued_ms"].as_u64(),
            waiting_ms: block["waiting_ms"].as_u64(),
            ..SessionTranscriptEvent::new(SessionTranscriptEventKind::ToolUse)
        };
        if let Some(run) = &mut self.native_run {
            event.span_id = block["id"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .map(str::to_owned);
            if run.claude.is_none() || record["isVirtual"] != true {
                event.offset_ms = run.offset_ms(record);
            }
        }
        SessionTranscriptEvent::append(&mut self.transcript_events, event);
    }
}
