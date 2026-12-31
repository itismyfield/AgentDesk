use super::{
    SessionTranscriptEvent, SessionTranscriptEventKind, WatcherToolState, finish_tool,
    format_tool_input,
};
use crate::domain::provider::ProviderKind;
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
struct ToolTime {
    order: usize,
    runs_alone: bool,
    called: Option<DateTime<Utc>>,
    ended: Option<DateTime<Utc>>,
    ran: Option<u64>,
}

#[derive(Clone, Default)]
struct ToolTimes(BTreeMap<String, ToolTime>);

impl ToolTimes {
    fn observe(&mut self, record: &Value) {
        let at = claude_transcript_line_timestamp(record);
        if record["type"] == "assistant" {
            let called = at.filter(|_| record["isVirtual"] != true);
            for block in blocks(record).filter(|block| block["type"] == "tool_use") {
                if let Some(span) = tool_id(&block["id"]) {
                    let order = self.0.len();
                    let name = block["name"].as_str();
                    self.0
                        .entry(span.to_owned())
                        .and_modify(|time| *time = ToolTime::default())
                        .or_insert(ToolTime {
                            order,
                            runs_alone: matches!(
                                name,
                                Some("Bash" | "Edit" | "Write" | "NotebookEdit")
                            ),
                            called,
                            ..ToolTime::default()
                        });
                }
            }
        } else if record["type"] == "user" {
            for (span, _) in tool_results(record) {
                let Some((order, called @ Some(_))) =
                    self.0.get(span).map(|time| (time.order, time.called))
                else {
                    continue;
                };
                let freed = self
                    .0
                    .values()
                    .filter(|time| time.runs_alone && time.order < order && time.ended < at)
                    .filter_map(|time| time.ended)
                    .max();
                if let Some(time) = self.0.get_mut(span) {
                    time.called = None;
                    time.ended = at;
                    time.ran =
                        offset_ms(called.max(freed), record).and_then(|ms| u64::try_from(ms).ok());
                }
            }
        }
    }

    fn apply(&self, events: &mut [SessionTranscriptEvent]) {
        for event in events {
            if !matches!(event.tool_name.as_deref(), Some("Agent" | "Task"))
                && let Some(time) = event.span_id.as_ref().and_then(|span| self.0.get(span))
            {
                event.exec_ms = time.ran;
            }
        }
    }
}

#[derive(Clone, Default)]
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

fn task_key(id: &str) -> String {
    crate::domain::outbound::key::outbound_full_fingerprint(&[id])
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

    fn observe_results(
        &mut self,
        record: &Value,
        events: &mut Vec<SessionTranscriptEvent>,
        live: bool,
    ) {
        use crate::services::claude_tui::activity::events::{
            TaskResult, agent_id_from_tool_use_result, background_task_id, task_result,
        };

        let shared = self.record_result_span(record);
        for (span, block) in tool_results(record) {
            let call = self.calls.get_mut(span);
            if call.as_ref().is_some_and(|c| c.ambiguous) {
                continue;
            }
            let origin = &block["sourceToolAssistantUUID"];
            let uuid = call
                .as_ref()
                .and_then(|c| c.uuid.as_deref())
                .or_else(|| self.other_origins.get(span)?.as_deref());
            if !origin.is_null() && origin.as_str() != uuid {
                continue;
            }
            let aggregate = if block["toolUseResult"].is_object() {
                block
            } else if shared == Some(span) {
                record
            } else {
                block
            };
            let Some(event) = events.iter_mut().rev().find(|e| {
                e.kind == SessionTranscriptEventKind::ToolUse && e.span_id.as_deref() == Some(span)
            }) else {
                continue;
            };
            let result = task_result(block, aggregate);
            let nested = event.parent_span_id.is_some();
            if result != TaskResult::Running
                && let Some(outcome) = super::finish_call(
                    event,
                    result == TaskResult::Refused || record["is_error"] == true,
                    live,
                )
            {
                events.push(outcome);
            }
            if nested {
                continue;
            }
            let key = || {
                background_task_id(aggregate)
                    .map(str::to_owned)
                    .or_else(|| agent_id_from_tool_use_result(aggregate))
            };
            let task = match result {
                TaskResult::Running => Some(("running", key())),
                TaskResult::Stopped(id) => Some(("stopped", Some(id.to_owned()))),
                _ => None,
            };
            if let Some((status, id)) = task {
                events.push(SessionTranscriptEvent {
                    span_id: (status != "stopped").then(|| span.to_owned()),
                    task_id: id.as_deref().map(task_key),
                    status: Some(status.to_owned()),
                    ..SessionTranscriptEvent::new(SessionTranscriptEventKind::Task)
                });
            }
            let Some(call) = call.filter(|_| result != TaskResult::Refused) else {
                continue;
            };
            if let Some(child) = agent_id_from_tool_use_result(aggregate) {
                call.associate(child);
            }
            let data = &aggregate["toolUseResult"];
            let usage = (
                data["totalDurationMs"].as_u64(),
                data["totalTokens"].as_u64(),
            );
            if result != TaskResult::Running {
                call.record_usage(usage);
            }
        }
    }

    fn observe_notice(&mut self, record: &Value, events: &mut Vec<SessionTranscriptEvent>) {
        use crate::services::chat::subagent_events::task_notice;
        if let Some(note) = task_notice(record) {
            self.record_notice(note, events);
        }
        if record["type"] == "attachment"
            && record["attachment"]["type"] == "poll_events"
            && let Some(envelopes) = record["attachment"]["envelopes"].as_array()
        {
            for envelope in envelopes.iter().filter_map(Value::as_str) {
                crate::services::claude_tui::activity::events::poll_notices(envelope, |text| {
                    if text.trim_start().starts_with("<task-notification>") {
                        self.record_notice(
                            adk_runtime::services::tui_task_card::parse_task_notification(text),
                            events,
                        );
                    }
                });
            }
        }
    }

    fn record_notice(
        &mut self,
        note: adk_runtime::services::tui_task_card::TaskNotification,
        events: &mut Vec<SessionTranscriptEvent>,
    ) {
        use crate::services::chat::subagent_events::{
            notice_is_waiting, notification_is_error, notification_is_terminal,
        };
        if notice_is_waiting(&note) || !note.status.as_deref().is_some_and(notification_is_terminal)
        {
            return;
        }
        if note.tool_use_id.is_some()
            || note.task_id.is_some()
            || crate::services::imsg_reply::channel_role().is_some()
        {
            events.push(SessionTranscriptEvent {
                span_id: note.tool_use_id.clone(),
                task_id: note.task_id.as_deref().map(task_key),
                status: Some("completed".into()),
                ..SessionTranscriptEvent::new(SessionTranscriptEventKind::Task)
            });
        }
        if note.kind() != "subagent" || note.status.as_deref().is_some_and(notification_is_error) {
            return;
        }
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
                {
                    if row["type"] == "user" {
                        for (span, block) in tool_results(row) {
                            if let Some((_, event)) = self.inline.iter_mut().find(|(id, event)| {
                                id.as_deref() == child
                                    && event.parent_span_id.as_deref() == Some(parent)
                                    && event.span_id.as_deref() == Some(span)
                            }) {
                                finish_tool(
                                    event,
                                    block["is_error"] == true || row["is_error"] == true,
                                );
                            }
                        }
                    }
                    if row["type"] != "assistant" {
                        return true;
                    }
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
        if self.calls.is_empty() {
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
    pub(in crate::services::chat) fn for_native_claude_run(
        started_at: Option<DateTime<Utc>>,
        session: &str,
    ) -> Self {
        let claude = ClaudeTools {
            session: session.to_owned(),
            started_at,
            ..ClaudeTools::default()
        };
        Self {
            native_run: Some(NativeRun {
                started_at,
                claude: Some(Box::new(claude)),
            }),
            ..Self::new()
        }
    }

    pub(in crate::services::chat) fn for_native_codex_run(opener: Option<&Value>) -> Self {
        let mut tools = Self::new();
        tools.set_provider(&ProviderKind::Codex);
        if let Some(opener) = opener {
            tools.codex_rollout.decode(opener);
            tools.observe_native_codex_run(opener);
        }
        tools
    }

    pub(super) fn observe_codex_user(&mut self, record: &Value) {
        if record["type"] == "event_msg"
            && record["payload"]["type"] == "user_message"
            && crate::services::imsg_reply::channel_role().is_some()
            && std::mem::replace(&mut self.codex_user_seen, true)
        {
            self.transcript_events.push(SessionTranscriptEvent::new(
                SessionTranscriptEventKind::User,
            ));
        }
    }

    pub(in crate::services::chat) fn observe_native_codex_head(
        &mut self,
        head: impl BufRead,
    ) -> Result<(), String> {
        for line in head.split(b'\n') {
            let line = line.map_err(|error| error.to_string())?;
            if let Ok(record) = serde_json::from_slice::<Value>(&line) {
                self.observe_codex_user(&record);
                if record["type"] == "turn_context" {
                    self.codex_rollout.decode(&record);
                }
            }
        }
        Ok(())
    }

    pub(super) fn tool_call(&mut self, span: &str) -> Option<&mut SessionTranscriptEvent> {
        self.transcript_events.iter_mut().rev().find(|event| {
            event.kind == SessionTranscriptEventKind::ToolUse
                && event.span_id.as_deref() == Some(span)
        })
    }

    pub(super) fn observe_native_claude_record(&mut self, record: &Value) -> bool {
        let Some(tools) = self.native_run.as_mut().and_then(|run| run.claude.as_mut()) else {
            if record["type"] == "user" {
                for (span, block) in tool_results(record) {
                    if let Some(event) = self.tool_call(span) {
                        finish_tool(
                            event,
                            block["is_error"] == true || record["is_error"] == true,
                        );
                    }
                }
            }
            return false;
        };
        if tools.observe_record(record) {
            return true;
        }
        if record["type"] == "user" {
            tools.observe_results(record, &mut self.transcript_events, self.live);
        }
        tools.observe_notice(record, &mut self.transcript_events);
        false
    }

    pub(in crate::services::chat) fn native_codex_started_at(&self) -> Option<DateTime<Utc>> {
        self.native_run
            .as_ref()
            .filter(|_| self.native_codex_enabled)?
            .started_at
    }

    pub(in crate::services::chat) fn native_claude_through(&self) -> Option<DateTime<Utc>> {
        self.native_run.as_ref()?.claude.as_ref()?.through
    }

    pub(in crate::services::chat) fn attach_native_claude_tools(&mut self, transcript: &Path) {
        if let Some(tools) = self.native_run.as_mut().and_then(|run| run.claude.take()) {
            tools.attach(transcript, &mut self.transcript_events);
        }
    }

    pub(super) fn observe_native_codex_run(&mut self, record: &Value) {
        if self.native_run.is_none()
            && record["payload"]["type"] == "task_started"
            && self.codex_rollout.reading_started_turn()
        {
            self.native_run = Some(NativeRun {
                started_at: claude_transcript_line_timestamp(record),
                claude: None,
            });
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
        let mut event = SessionTranscriptEvent {
            tool_name: Some(name.to_string()),
            span_id: tool_id(&block["id"]).map(str::to_owned),
            summary: (!summary.is_empty()).then_some(summary),
            content: input,
            status: Some("running".to_string()),
            model: record["message"]["model"].as_str().map(str::to_owned),
            queued_ms: block["queued_ms"].as_u64(),
            waiting_ms: block["waiting_ms"].as_u64(),
            ..SessionTranscriptEvent::new(SessionTranscriptEventKind::ToolUse)
        };
        if let Some(run) = &mut self.native_run {
            event.offset_ms = offset_ms(run.started_at, record);
            if let Some(tools) = run.claude.as_mut()
                && let Some(span) = tool_id(&block["id"])
            {
                event.parent_span_id = tools.repl_calls.parent(span);
                if block["input"]["run_in_background"] == true {
                    event.status = Some("in_progress".into());
                }
                tools.observe_call(span, record, matches!(name, "Agent" | "Task"));
            }
        }
        SessionTranscriptEvent::append(&mut self.transcript_events, event);
    }
}
