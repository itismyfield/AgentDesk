use super::{
    SessionTranscriptEvent, SessionTranscriptEventKind, WatcherToolState, format_tool_input,
};
use crate::domain::provider::ProviderKind;
use crate::services::claude_tui::activity::BashDurations;
use crate::services::claude_tui::transcript_tail::claude_transcript_line_timestamp;
use crate::services::tui_o::writer::ReplCalls;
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

#[derive(Clone, Default)]
struct CallTime {
    requested: Option<DateTime<Utc>>,
    origin: Option<String>,
    finished: Option<DateTime<Utc>>,
    bash: bool,
    overlaps: bool,
}

#[derive(Clone, Default)]
struct ToolTimes {
    calls: BTreeMap<String, CallTime>,
    pending_bash: BTreeSet<String>,
}

#[derive(Default)]
pub(in crate::services::discord::turn_finalizer) struct BashWindows(BTreeMap<String, u64>);

impl BashWindows {
    pub(in crate::services::discord::turn_finalizer) fn apply(
        &self,
        events: &mut [SessionTranscriptEvent],
        measured: &BashDurations,
    ) {
        for event in events {
            if event.tool_name.as_deref() == Some("Bash")
                && event.parent_span_id.is_none()
                && let Some(id) = event.span_id.as_deref()
                && let Some(window) = self.0.get(id)
                && let Some(ms) = measured.get(id)
            {
                event.exec_ms = ms.filter(|ms| ms <= window);
            }
        }
    }
}

impl ToolTimes {
    fn observe(&mut self, record: &Value) {
        if record["type"] == "assistant" {
            let real = record["isVirtual"] != true;
            let requested = claude_transcript_line_timestamp(record).filter(|_| real);
            for block in blocks(record).filter(|block| block["type"] == "tool_use") {
                let Some(span) = tool_id(&block["id"]) else {
                    continue;
                };
                if let Some(old) = self.calls.get_mut(span) {
                    old.requested = None;
                    old.finished = None;
                    continue;
                }
                let bash = real && block["name"] == "Bash";
                let overlaps = bash && !self.pending_bash.is_empty();
                if bash {
                    if self.pending_bash.len() == 1
                        && let Some(old) = self
                            .pending_bash
                            .first()
                            .and_then(|id| self.calls.get_mut(id))
                    {
                        old.overlaps = true;
                    }
                    self.pending_bash.insert(span.into());
                }
                self.calls.insert(
                    span.into(),
                    CallTime {
                        requested,
                        origin: bash
                            .then(|| tool_id(&record["uuid"]))
                            .flatten()
                            .map(str::to_owned),
                        finished: None,
                        bash,
                        overlaps,
                    },
                );
            }
        } else if record["type"] == "user" && record["isVirtual"] != true {
            let single = tool_results(record).nth(1).is_none();
            for (span, block) in tool_results(record) {
                let Some(call) = self.calls.get_mut(span) else {
                    continue;
                };
                if self.pending_bash.contains(span)
                    && [
                        block.get("sourceToolAssistantUUID"),
                        single
                            .then(|| record.get("sourceToolAssistantUUID"))
                            .flatten(),
                    ]
                    .into_iter()
                    .flatten()
                    .filter(|id| !id.is_null())
                    .any(|id| tool_id(id).is_none_or(|id| Some(id) != call.origin.as_deref()))
                {
                    continue;
                }
                if call.finished.is_none()
                    && let (Some(start), Some(end)) =
                        (call.requested, claude_transcript_line_timestamp(record))
                    && end >= start
                {
                    call.finished = Some(end);
                    self.pending_bash.remove(span);
                }
            }
        }
    }

    fn apply(&self, events: &mut [SessionTranscriptEvent]) -> BashWindows {
        let mut by_time: Vec<_> = self
            .calls
            .iter()
            .filter_map(|(span, call)| {
                call.bash
                    .then_some((call.requested?, call.finished?, span.as_str()))
            })
            .collect();
        by_time.sort_unstable();
        let mut out_of_order = BTreeSet::new();
        let mut furthest = None;
        for (start, end, span) in by_time {
            if let Some((latest, earlier)) = furthest {
                if start < latest {
                    out_of_order.insert(earlier);
                    out_of_order.insert(span);
                }
                if end <= latest {
                    continue;
                }
            }
            furthest = Some((end, span));
        }
        let mut windows = BashWindows::default();
        for event in events {
            if !matches!(event.tool_name.as_deref(), Some("Agent" | "Task"))
                && let Some(span) = event.span_id.as_ref()
                && let Some(call) = self.calls.get(span)
            {
                let elapsed = call
                    .requested
                    .zip(call.finished)
                    .and_then(|(start, end)| u64::try_from((end - start).num_milliseconds()).ok());
                event.exec_ms =
                    elapsed.filter(|_| !call.overlaps && !out_of_order.contains(span.as_str()));
                if event.tool_name.as_deref() == Some("Bash")
                    && event.parent_span_id.is_none()
                    && let Some(elapsed) = elapsed
                {
                    windows.0.insert(span.clone(), elapsed);
                }
            }
        }
        windows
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
    repl_calls: ReplCalls,
    inline: Vec<(Option<String>, SessionTranscriptEvent)>,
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
    fn observe_call(&mut self, span: &str, record: &Value, agent: bool) {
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

    fn observe_results(&mut self, record: &Value) {
        use crate::services::claude_tui::activity::events::{
            agent_id_from_tool_use_result, tool_use_result_is_async_launch,
        };

        let shared = self.record_result_span(record);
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
            if let Some(child) = agent_id_from_tool_use_result(aggregate) {
                call.associate(child);
            }
            let result = &aggregate["toolUseResult"];
            let usage = (
                result["totalDurationMs"].as_u64(),
                result["totalTokens"].as_u64(),
            );
            if !tool_use_result_is_async_launch(aggregate) {
                call.record_usage(usage);
            }
        }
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
            (block["type"] == "tool_use").then_some(())?;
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
                offset_ms: offset_ms(started_at, record),
                ..SessionTranscriptEvent::new(SessionTranscriptEventKind::ToolUse)
            })
        })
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
            if let Some(parent) = parent
                && self.calls.get(parent).is_some_and(AgentCall::can_project)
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
                    && row["type"] == "assistant"
                {
                    for event in Self::child_tools(self.started_at, parent, row, !progress) {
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
        self.repl_calls.observe(record);
        if record["type"] == "user" {
            self.observe_results(record);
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

    fn attach(
        mut self,
        transcript: &Path,
        events: &mut Vec<SessionTranscriptEvent>,
    ) -> BashWindows {
        let windows = self.times.apply(events);
        if self.calls.is_empty() {
            return windows;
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
                if old.parent_span_id != event.parent_span_id {
                    old.parent_span_id = None;
                }
                old.exec_ms = old.exec_ms.or(event.exec_ms);
            } else if unique.len() < MAX_CHILD_TOOLS {
                positions.insert(span.clone(), unique.len());
                unique.push(event);
            }
        };
        for (child, event) in std::mem::take(&mut self.inline) {
            if let Some(parent) = event.parent_span_id.as_deref()
                && matches(parent, child.as_deref())
            {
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
        windows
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
            repl_calls: ReplCalls::default(),
            inline: Vec::new(),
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

    pub(in crate::services::discord::turn_finalizer) fn attach_native_claude_tools(
        &mut self,
        transcript: &Path,
    ) -> BashWindows {
        self.native_run
            .as_mut()
            .and_then(|run| run.claude.take())
            .map(|tools| tools.attach(transcript, &mut self.transcript_events))
            .unwrap_or_default()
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
        self.any_tool_used = true;
        self.has_post_tool_text = false;
        let name = block.get("name").and_then(Value::as_str).unwrap_or("Tool");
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
            event.offset_ms = run.offset_ms(record);
            if let Some(tools) = run.claude.as_mut()
                && let Some(span) = tool_id(&block["id"])
            {
                event.parent_span_id = tools.repl_calls.parent(span);
                tools.observe_call(span, record, matches!(name, "Agent" | "Task"));
            }
        }
        SessionTranscriptEvent::append(&mut self.transcript_events, event);
    }
}
