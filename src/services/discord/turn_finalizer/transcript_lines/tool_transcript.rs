use super::{
    SessionTranscriptEvent, SessionTranscriptEventKind, WatcherToolState, format_tool_input,
};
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
const CHILD_READ_BYTES: u64 = 256 * 1024;
const TURN_CHILD_BYTES: u64 = 2 * 1024 * 1024;
const MAX_CHILD_TOOLS: usize = 512;

#[derive(Clone)]
pub(super) struct NativeRun {
    started_at: Option<DateTime<Utc>>,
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

#[derive(Clone)]
struct AgentCall {
    uuid: Option<String>,
    at: Option<DateTime<Utc>>,
    child: Option<String>,
    ambiguous: bool,
}

impl AgentCall {
    fn associate(&mut self, child: String) {
        if self.child.as_ref().is_some_and(|old| old != &child) {
            self.ambiguous = true;
        } else {
            self.child = Some(child);
        }
    }
}

#[derive(Clone)]
struct ClaudeTools {
    session: String,
    started_at: Option<DateTime<Utc>>,
    through: Option<DateTime<Utc>>,
    calls: BTreeMap<String, AgentCall>,
    inline: Vec<SessionTranscriptEvent>,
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

fn tool_id(value: &Value) -> Option<&str> {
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
    fn observe_call(&mut self, span: &str, record: &Value) {
        if let Some(existing) = self.calls.get_mut(span) {
            existing.ambiguous = true;
        } else if self.calls.len() < MAX_AGENTS {
            self.calls.insert(
                span.into(),
                AgentCall {
                    uuid: tool_id(&record["uuid"]).map(str::to_owned),
                    at: claude_transcript_line_timestamp(record),
                    child: None,
                    ambiguous: false,
                },
            );
        }
    }

    fn observe_results(&mut self, record: &Value) {
        use crate::services::claude_tui::activity::events::agent_id_from_tool_use_result;

        let results = blocks(record).filter_map(|block| {
            (block["type"] == "tool_result").then_some(())?;
            Some((tool_id(&block["tool_use_id"])?, block))
        });
        for (index, (span, block)) in results.enumerate() {
            let Some(call) = self.calls.get_mut(span) else {
                continue;
            };
            let origin = block["sourceToolAssistantUUID"].as_str().or_else(|| {
                (index == 0)
                    .then(|| record["sourceToolAssistantUUID"].as_str())
                    .flatten()
            });
            if block["is_error"] == true
                || origin.is_some_and(|uuid| call.uuid.as_deref() != Some(uuid))
            {
                continue;
            }
            let aggregate = if block["toolUseResult"].is_object() || index != 0 {
                block
            } else {
                record
            };
            if let Some(child) = agent_id_from_tool_use_result(aggregate) {
                call.associate(child);
            }
        }
    }

    fn child_tools<'a>(
        &'a self,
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
                offset_ms: offset_ms(self.started_at, record),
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
                && let Some(call) = self.calls.get(parent).filter(|call| !call.ambiguous)
            {
                let row = if progress {
                    &record["data"]["message"]
                } else {
                    record
                };
                let nested = child_id(row);
                let hinted = progress.then(|| child_id(&record["data"])).flatten();
                let matches_child = nested
                    .zip(hinted)
                    .is_none_or(|(inner, outer)| inner == outer)
                    && call.child.as_deref().is_none_or(|child| {
                        [nested, hinted].into_iter().flatten().all(|id| id == child)
                    });
                if session_id(row).is_none_or(|session| session == self.session)
                    && matches_child
                    && row["type"] == "assistant"
                {
                    let room = MAX_CHILD_TOOLS.saturating_sub(self.inline.len());
                    let events: Vec<_> = self
                        .child_tools(parent, row, !progress)
                        .take(room)
                        .collect();
                    self.inline.extend(events);
                }
            }
            return true;
        }
        self.through = self.through.max(claude_transcript_line_timestamp(record));
        if record["type"] == "user" {
            self.observe_results(record);
        }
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
            if row["type"] == "assistant"
                && child_parent(&row).is_ok_and(|id| id.is_none_or(|span| span == parent))
                && claude_transcript_line_timestamp(&row)
                    .is_some_and(|at| (launched..=through).contains(&at))
            {
                let room = MAX_CHILD_TOOLS.saturating_sub(events.len());
                events.extend(self.child_tools(parent, &row, false).take(room));
            }
        }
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
        if self.calls.is_empty() {
            return;
        }
        let mut remaining = TURN_CHILD_BYTES;
        let mut duplicates = BTreeSet::new();
        let mut seen = BTreeSet::new();
        for child in self.calls.values().filter_map(|call| call.child.as_deref()) {
            if !seen.insert(child) {
                duplicates.insert(child);
            }
        }
        for (parent, call) in &self.calls {
            if remaining == 0 || self.inline.len() >= MAX_CHILD_TOOLS {
                break;
            }
            let Some(child) = call
                .child
                .as_deref()
                .filter(|child| !duplicates.contains(child))
            else {
                continue;
            };
            if !call.ambiguous
                && let Some(found) =
                    self.read_child(transcript, parent, call, child, &mut remaining)
            {
                let room = MAX_CHILD_TOOLS - self.inline.len();
                self.inline.extend(found.into_iter().take(room));
            }
        }
        if self.inline.is_empty() {
            return;
        }
        let occupied: BTreeSet<_> = events.iter().filter_map(|e| e.span_id.as_deref()).collect();
        let mut owners = BTreeMap::<String, Option<String>>::new();
        for event in &self.inline {
            let (Some(span), Some(parent)) =
                (event.span_id.as_ref(), event.parent_span_id.as_ref())
            else {
                continue;
            };
            if occupied.contains(span.as_str())
                || self.calls.get(parent).is_none_or(|call| call.ambiguous)
            {
                continue;
            }
            owners
                .entry(span.clone())
                .and_modify(|old| {
                    if old.as_ref() != Some(parent) {
                        *old = None;
                    }
                })
                .or_insert_with(|| Some(parent.clone()));
        }
        let mut children = BTreeMap::<String, Vec<_>>::new();
        for child in self.inline {
            if let (Some(span), Some(parent)) = (&child.span_id, &child.parent_span_id)
                && owners.get(span).and_then(Option::as_ref) == Some(parent)
            {
                owners.remove(span);
                children.entry(parent.clone()).or_default().push(child);
            }
        }
        for nested in children.values_mut() {
            nested.sort_by_key(|event| (event.offset_ms.is_none(), event.offset_ms));
        }
        for i in (0..events.len()).rev() {
            if let Some(nested) = events[i]
                .span_id
                .as_ref()
                .and_then(|span| children.remove(span))
            {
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

    pub(super) fn observe_native_claude_record(&mut self, record: &Value) -> bool {
        self.native_run
            .as_mut()
            .and_then(|run| run.claude.as_mut())
            .is_some_and(|tools| tools.observe_record(record))
    }

    pub(in crate::services::discord) fn attach_native_claude_tools(&mut self, transcript: &Path) {
        if let Some(tools) = self.native_run.as_mut().and_then(|run| run.claude.take()) {
            tools.attach(transcript, &mut self.transcript_events);
        }
    }

    pub fn restore_native_codex(
        &mut self,
        decoder: crate::services::codex_tui::rollout_tail::RolloutRecordDecoder,
        response: &mut String,
    ) {
        *response = decoder.response().to_string();
        self.native_run = decoder.has_started_turn().then_some(NativeRun::codex(None));
        self.codex_rollout = decoder;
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
            ..SessionTranscriptEvent::new(SessionTranscriptEventKind::ToolUse)
        };
        if let Some(run) = &mut self.native_run {
            event.span_id = block["id"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .map(str::to_owned);
            event.offset_ms = run.offset_ms(record);
            if matches!(name, "Agent" | "Task")
                && let Some(tools) = run.claude.as_mut()
                && let Some(span) = tool_id(&block["id"])
            {
                tools.observe_call(span, record);
            }
        }
        SessionTranscriptEvent::append(&mut self.transcript_events, event);
    }
}
