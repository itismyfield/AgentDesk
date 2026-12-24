#[path = "recorded_output.rs"]
mod recorded;
pub(super) use recorded::{
    AUTONOMOUS_STOP, PermissionFrames, PromptReader, context_loss_intent, system_intent, timer_key,
};
pub use recorded::{
    RecordedPrompt, RecordedTerminal, prompt_action, prompt_intent, recorded_prompt,
};
pub(crate) use recorded::{Segments, pending_timer};

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, btree_map};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{Entry, Record};
use crate::domain::tool_summary::{class, text as safe_text, tool_key};
use crate::services::agy_acp::{
    dialect::Dialect,
    model::ModelOptions,
    protocol::{RecordedToolSpan, ToolCall, first_text, native_command_with_exit},
    rpc::{self, Inbound},
    wire::{self, SessionUpdate},
};
pub use crate::services::agy_acp::{model::SelectedModel, wire::StopReason};
use crate::services::tui_o::writer::{render_activity_thought, render_activity_tool};
use crate::services::turn_summary_line::{self, Footer, Model, Outcome, quota::Quota};

#[derive(Debug, Deserialize)]
pub struct Cost {
    pub amount: f64,
    pub currency: String,
}

#[derive(Debug, Deserialize)]
pub struct ContextUsage {
    pub used: u64,
    pub size: u64,
    pub cost: Option<Cost>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub total_tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub thought_tokens: Option<u64>,
    pub cached_read_tokens: Option<u64>,
    pub cached_write_tokens: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct Location {
    pub path: String,
    pub line: Option<u64>,
}

pub(super) fn capture_images(update: &Value) -> Value {
    use crate::services::discord::outbound::image_format::{MAX_IMAGE_BYTES, check_bytes};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let call = ToolCall::from_update(update);
    if call.id.is_empty() || call.status != Some("completed") {
        return Value::Null;
    }
    let capture = |location: &Value| {
        let path = std::path::Path::new(location["path"].as_str()?);
        if !path.is_absolute() {
            return None;
        }
        let mut file = std::fs::File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.len() > MAX_IMAGE_BYTES as u64 {
            return None;
        }
        let mut bytes = Vec::new();
        file.by_ref().take(12).read_to_end(&mut bytes).ok()?;
        let mime = ["image/png", "image/jpeg", "image/gif", "image/webp"]
            .into_iter()
            .find(|mime| check_bytes(mime, &bytes).is_ok())?;
        file.take((MAX_IMAGE_BYTES - bytes.len()) as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        check_bytes(mime, &bytes).ok()?;
        Some(json!({"type":"image","media_type":mime,"data":STANDARD.encode(bytes)}))
    };
    let content: Vec<_> = update["locations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(capture)
        .collect();
    if content.is_empty() {
        Value::Null
    } else {
        json!({"call_id":call.id,"content":content})
    }
}

#[derive(Debug, Default)]
pub struct Tool {
    pub(crate) images: Vec<crate::services::tui_o::writer::tool_images::ToolImage>,
    pub title: Option<String>,
    pub name: Option<String>,
    pub kind: Option<String>,
    pub status: Option<String>,
    pub locations: Vec<Location>,
    pub command: Option<String>,
    pub cwd: Option<String>,
    pub exit_code: Option<i64>,
    pub path: Option<String>,
    pub query: Option<String>,
    pub url: Option<String>,
    pub mcp_server: Option<String>,
    pub mcp_tool: Option<String>,
    pub task_action: Option<String>,
    pub steps_only: bool,
    pub(crate) input: Map<String, Value>,
    pub(crate) observed_ms: Option<i64>,
    pub(crate) ended_ms: Option<i64>,
    pub(crate) recorded_status: Option<&'static str>,
}

impl Tool {
    fn recorded_span(&self, id: &str, started_ms: Option<i64>) -> RecordedToolSpan {
        let elapsed = |from: Option<i64>, to: Option<i64>| {
            to?.checked_sub(from?).filter(|elapsed| *elapsed >= 0)
        };
        RecordedToolSpan {
            call_id: id.into(),
            tool_name: class(self.card_name().unwrap_or("Tool").trim()),
            status: self.recorded_status.map(str::to_owned),
            offset_ms: elapsed(started_ms, self.observed_ms),
            exec_ms: elapsed(self.observed_ms, self.ended_ms).map(i64::unsigned_abs),
        }
    }

    fn record_status(&mut self) {
        self.recorded_status = match (self.recorded_status, self.status.as_deref()) {
            (_, Some("failed")) => Some("failed"),
            (Some(status @ ("failed" | "cancelled")), _) => Some(status),
            (_, Some("canceled" | "cancelled")) => Some("cancelled"),
            (Some("completed"), _) | (_, Some("completed")) => Some("completed"),
            (_, Some("in_progress")) => Some("in_progress"),
            (None, Some("pending")) => Some("pending"),
            (status, _) => status,
        };
    }

    fn merge_stream(&mut self, call: &ToolCall<'_>, update: &Value) {
        if let Some(raw) = call.raw_input.as_object() {
            let fields = raw.iter().filter(|(_, value)| {
                value.as_str().map_or(value.is_number(), |text| {
                    text.len() <= wire::TOOL_TEXT_BYTES
                })
            });
            self.input
                .extend(fields.map(|(key, value)| (key.clone(), value.clone())));
        }
        let raw = |key: &str| call.raw_input[key].as_str();
        let name = match (raw("server"), raw("tool")) {
            (Some(server), Some(tool)) => Some(format!("mcp__{server}__{tool}")),
            _ => update["_meta"]["claudeCode"]["toolName"]
                .as_str()
                .map(wire::bounded),
        };
        self.name = name.or(self.name.take());
        if let Some((query, _)) = call
            .title
            .and_then(|title| title.strip_prefix("Search for '")?.split_once('\''))
        {
            self.query = Some(wire::bounded(query));
        }
        if self.locations.len() > 1 {
            let others = self.locations.len() - 1;
            self.path = Some(format!("{} 외 {others}개", self.locations[0].path));
        }
    }

    fn merge(&mut self, call: ToolCall<'_>, update: &Value) {
        let native = native_command_with_exit(
            &ToolCall {
                kind: call.kind.or(self.kind.as_deref()),
                status: call.status.or(self.status.as_deref()),
                ..call
            },
            self.exit_code,
        );
        self.kind = native.kind;
        self.status = native.status;
        self.exit_code = native.exit_code;
        self.command = native.command.or(self.command.take());
        self.cwd = native.cwd.or(self.cwd.take());
        let input = |keys: &[&str]| first_text(&[(call.raw_input, keys)]).map(wire::bounded);
        self.title = call.title.map(wire::bounded).or(self.title.take());
        let named = update["name"]
            .as_str()
            .filter(|name| !name.trim().is_empty());
        let ids = ["edit_file", "call_mcp_tool", "manage_task", "update_steps"];
        let title = call.title.map(tool_key);
        self.name = named
            .map(wire::bounded)
            .or(self.name.take())
            .or_else(|| title.filter(|name| ids.contains(&name.as_str())));
        let paths = [
            "AbsolutePath",
            "TargetFile",
            "SearchPath",
            "path",
            "file_path",
            "Path",
        ];
        self.path = input(&paths).or(self.path.take());
        self.mcp_server = input(&["ServerName"]).or(self.mcp_server.take());
        self.mcp_tool = input(&["ToolName"]).or(self.mcp_tool.take());
        self.task_action = input(&["Action"]).or(self.task_action.take());
        self.steps_only |= call
            .raw_input
            .as_object()
            .is_some_and(|raw| raw.len() == 1 && raw.get("steps").is_some_and(Value::is_array));
        self.query = input(&["Query", "Pattern", "query", "pattern"]).or(self.query.take());
        self.url = input(&["Url", "url"]).or(self.url.take());
        if let Ok(locations) = Vec::deserialize(&update["locations"]) {
            self.locations = locations;
        }
    }

    fn card_name(&self) -> Option<&str> {
        self.name.as_deref().or(match self.kind.as_deref() {
            Some("execute") => Some("Bash"),
            Some("read") => Some("Read"),
            Some("edit") => Some("Edit"),
            Some("write") => Some("Write"),
            Some("search") => Some("Grep"),
            Some("fetch") => Some("WebFetch"),
            _ => None,
        })
    }

    fn card(&self, name: &str) -> String {
        let location = self.locations.first().filter(|_| self.locations.len() == 1);
        let mut input = json!({
            "ServerName": self.mcp_server,
            "ToolName": self.mcp_tool,
            "Action": self.task_action,
            "command": self.command,
            "path": self.path.as_deref().or_else(|| location.map(|item| item.path.as_str())),
            "offset": location
                .filter(|item| self.path.as_deref().is_none_or(|path| path == item.path.as_str()))
                .and_then(|item| item.line),
            "query": self.query,
            "url": self.url,
        });
        if let Some(fields) = input.as_object_mut() {
            fields.extend(self.input.clone());
        }
        let status = match self.status.as_deref() {
            Some("completed") => '✓',
            Some("failed") => '✗',
            Some("cancelled" | "canceled") => '·',
            _ => '?',
        };
        render_activity_tool(name, &input.to_string(), self.cwd.as_deref(), status)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Activity {
    Thought(String),
    Tool(String),
    Message,
    Plan,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderedActivity {
    pub ordinal: usize,
    pub piece: usize,
    pub body_offset: usize,
    pub payload: String,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    #[default]
    Fresh,
    Thinking,
    Text,
    ToolEnded,
    Ready,
}

#[derive(Debug, Default)]
pub struct TurnOutput {
    pub body: String,
    pub activity: Vec<(usize, Activity)>,
    pub tools: BTreeMap<String, Tool>,
    pub usage: Option<ContextUsage>,
    pub responses: BTreeMap<u64, (StopReason, Option<TokenUsage>)>,
    pub model: Option<SelectedModel>,
    pub(super) progress: u64,
    pub(super) step: Step,
    pub(super) open_tools: BTreeSet<String>,
    pub(crate) dialect: Dialect,
    pub(super) message: Option<String>,
    pub(super) reply_breaks: Vec<usize>,
    pub(super) plan: String,
}

fn plan_card(entries: &Value) -> Option<String> {
    const ROWS: usize = 12;
    let entries = entries.as_array().filter(|entries| !entries.is_empty())?;
    let done = entries
        .iter()
        .filter(|entry| entry["status"] == "completed")
        .count();
    let mut card = format!("-# 할 일 {done}/{}", entries.len());
    for entry in entries.iter().take(ROWS) {
        let mark = match entry["status"].as_str() {
            Some("completed") => '✓',
            Some("in_progress") => '▸',
            _ => '·',
        };
        let text = entry["content"]
            .as_str()
            .and_then(|raw| safe_text(raw, 120));
        card.push_str(&format!("\n-# {mark} {}", text.as_deref().unwrap_or("…")));
    }
    if let Some(more) = entries.len().checked_sub(ROWS).filter(|more| *more > 0) {
        card.push_str(&format!("\n-# 외 {more}개"));
    }
    Some(card)
}

impl TurnOutput {
    pub(crate) fn recorded_tool_spans(&self, started_ms: Option<i64>) -> Vec<RecordedToolSpan> {
        if self.dialect != Dialect::Agy {
            return Vec::new();
        }
        self.activity
            .iter()
            .filter_map(|(_, activity)| {
                let Activity::Tool(id) = activity else {
                    return None;
                };
                Some(self.tools.get(id)?.recorded_span(id, started_ms))
            })
            .collect()
    }

    pub(crate) fn token_usage(&self) -> Option<crate::domain::token_usage::TurnTokenUsage> {
        use crate::domain::token_usage::TurnTokenUsage;
        let mut total = None::<TurnTokenUsage>;
        for (_, usage) in self.responses.values() {
            let Some(usage) = usage else { continue };
            let read = usage.cached_read_tokens.unwrap_or(0);
            let write = usage.cached_write_tokens.unwrap_or(0);
            let (input, read, write) = if self.dialect.streams() {
                (usage.input_tokens, read, write)
            } else {
                usage
                    .input_tokens
                    .checked_sub(read)
                    .and_then(|v| v.checked_sub(write))
                    .map_or((usage.input_tokens, 0, 0), |input| (input, read, write))
            };
            let total = total.get_or_insert_with(TurnTokenUsage::default);
            total.input_tokens = total.input_tokens.saturating_add(input);
            total.cache_read_tokens = total.cache_read_tokens.saturating_add(read);
            total.cache_create_tokens = total.cache_create_tokens.saturating_add(write);
            total.output_tokens = total.output_tokens.saturating_add(usage.output_tokens);
        }
        total
    }

    fn reset(&mut self, model: Option<SelectedModel>) {
        self.tools.retain(|id, _| self.open_tools.contains(id));
        *self = Self {
            tools: std::mem::take(&mut self.tools),
            open_tools: std::mem::take(&mut self.open_tools),
            model,
            dialect: self.dialect,
            ..Default::default()
        };
    }

    pub(super) fn schedule(&self, id: &str) -> bool {
        self.tools
            .get(id)
            .and_then(|tool| tool.name.as_ref().or(tool.title.as_ref()))
            .is_some_and(|name| tool_key(name) == "schedule")
    }

    fn waiting(&self) -> bool {
        !self.dialect.streams() && self.step == Step::Ready && self.has_open_tool()
    }

    fn timer_ready(&self) -> bool {
        self.waiting() && self.open_tools.iter().all(|id| self.schedule(id))
    }

    pub(super) fn has_open_tool(&self) -> bool {
        !self.open_tools.is_empty()
    }

    pub(crate) fn reply_text(&self, start: usize, end: usize) -> Cow<'_, str> {
        let first = self.reply_breaks.partition_point(|offset| *offset < start);
        let mut cursor = start;
        let mut text = String::new();
        for &offset in self.reply_breaks[first..]
            .iter()
            .take_while(|&&offset| offset < end)
        {
            text.push_str(&self.body[cursor..offset]);
            text.push('\n');
            cursor = offset;
        }
        if text.is_empty() {
            return Cow::Borrowed(&self.body[start..end]);
        }
        text.push_str(&self.body[cursor..end]);
        Cow::Owned(text)
    }

    pub fn render_with_speech(
        &self,
        finished: bool,
        posted: &BTreeSet<usize>,
        speech: impl Fn(usize, usize, &str) -> Vec<RenderedActivity>,
    ) -> Vec<RenderedActivity> {
        let say = |ordinal: usize, mut start: usize, end: usize| {
            let mut cards = Vec::new();
            let cuts = posted
                .range(start + 1..end)
                .filter(|&&cut| self.body.is_char_boundary(cut));
            for &cut in cuts.chain([&end]) {
                let first = cards.len();
                let segment = speech(ordinal, cut, &self.reply_text(start, cut));
                cards.extend(segment.into_iter().map(|mut card| {
                    card.piece += first;
                    card
                }));
                start = cut;
            }
            cards
        };
        let end = if finished {
            self.activity.len()
        } else {
            self.activity
                .iter()
                .rposition(|(offset, item)| {
                    *offset < self.body.len() || !matches!(item, Activity::Thought(_))
                })
                .map_or(0, |index| index + 1)
        };
        let mut rendered = Vec::new();
        let mut spoken = 0;
        let mut activity = self.activity.iter().enumerate().peekable();
        while let Some((ordinal, (body_offset, item))) = activity.next() {
            if *body_offset > spoken {
                rendered.extend(say(ordinal, spoken, *body_offset));
                spoken = *body_offset;
            }
            if ordinal >= end {
                break;
            }
            let payloads = match item {
                Activity::Thought(text) => {
                    let mut block = text.clone();
                    while let Some((_, (next_offset, Activity::Thought(chunk)))) = activity.peek() {
                        if next_offset != body_offset {
                            break;
                        }
                        block.push_str(chunk);
                        activity.next();
                    }
                    render_activity_thought(&block)
                }
                Activity::Message => Vec::new(),
                Activity::Plan => vec![self.plan.clone()],
                Activity::Tool(id) => {
                    let Some(tool) = self.tools.get(id) else {
                        continue;
                    };
                    match tool.card_name() {
                        _ if tool.name.is_none() && tool.steps_only => continue,
                        Some(name) if tool_key(name) == "update_steps" => continue,
                        None if !finished && tool.title.as_deref().is_none_or(str::is_empty) => {
                            return rendered;
                        }
                        name => vec![tool.card(name.unwrap_or_default())],
                    }
                }
            };
            rendered.extend(payloads.into_iter().enumerate().map(|(piece, payload)| {
                RenderedActivity {
                    ordinal,
                    piece,
                    body_offset: *body_offset,
                    payload,
                }
            }));
        }
        if !finished && self.waiting() && self.body.len() > spoken {
            rendered.extend(say(self.activity.len(), spoken, self.body.len()));
        }
        rendered
    }

    pub fn completed_footer_with_quota(
        &self,
        elapsed_ms: Option<u64>,
        started: Option<DateTime<Utc>>,
        ended: Option<DateTime<Utc>>,
        quota: Option<Quota>,
    ) -> String {
        let model = self.model.as_ref();
        let name = model.map(|model| {
            model
                .name
                .as_deref()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(&model.id)
        });
        let context_pct = self.usage.as_ref().and_then(|usage| {
            (u128::from(usage.used) * 100)
                .checked_div(u128::from(usage.size))
                .map(|pct| pct.min(100) as u8)
        });
        turn_summary_line::render(
            Outcome::Completed,
            Footer {
                elapsed_ms,
                started,
                ended,
                model: Model {
                    name,
                    effort: model.and_then(|model| model.effort.as_deref()),
                    ..Model::default()
                },
                context_pct,
                quota,
            },
        )
    }

    fn update(&mut self, update: SessionUpdate<'_>, history: bool, observed_ms: Option<i64>) {
        match update {
            SessionUpdate::Text(text, message) if !text.is_empty() => {
                let message = message.filter(|id| self.dialect.streams() || !id.is_empty());
                if message.is_some() && self.message.as_deref() != message {
                    if self.dialect.streams() && !self.body.is_empty() {
                        self.activity.push((self.body.len(), Activity::Message));
                    } else if self.message.is_some()
                        && !self.body.ends_with('\n')
                        && !text.starts_with('\n')
                        && !text.starts_with("\r\n")
                    {
                        self.reply_breaks.push(self.body.len());
                    }
                    self.message = message.map(str::to_owned);
                }
                if self.step != Step::ToolEnded {
                    self.step = Step::Text;
                }
                self.body.push_str(&text);
            }
            SessionUpdate::Thought(text) if !text.is_empty() => {
                if matches!(self.step, Step::Fresh | Step::Ready) {
                    self.step = Step::Thinking;
                }
                self.activity
                    .push((self.body.len(), Activity::Thought(text)));
            }
            SessionUpdate::Tool(data) => {
                let new_call = data["sessionUpdate"] == "tool_call";
                if new_call && self.step == Step::Ready {
                    self.step = Step::Fresh;
                }
                let call = ToolCall::from_update(data);
                if call.id.is_empty() {
                    return;
                }
                let tool_progress = match wire::tool_open(new_call, call.status) {
                    Some(false) => {
                        self.step = match self.step {
                            Step::Fresh | Step::Ready => Step::Fresh,
                            _ => Step::ToolEnded,
                        };
                        self.open_tools.remove(call.id)
                    }
                    Some(true) => self.open_tools.insert(call.id.to_owned()),
                    None => false,
                };
                if history && !self.open_tools.contains(call.id) {
                    self.tools.remove(call.id);
                    return;
                }
                let tool = match self.tools.entry(call.id.to_owned()) {
                    btree_map::Entry::Occupied(entry) => entry.into_mut(),
                    btree_map::Entry::Vacant(entry) if new_call => {
                        if !history {
                            self.activity
                                .push((self.body.len(), Activity::Tool(entry.key().clone())));
                        }
                        entry.insert(Tool {
                            observed_ms,
                            ..Default::default()
                        })
                    }
                    _ => {
                        self.progress += u64::from(tool_progress);
                        return;
                    }
                };
                if tool_progress && !self.open_tools.contains(call.id) {
                    tool.ended_ms = observed_ms;
                }
                if self.dialect.streams() {
                    let stream = ToolCall::from_update(data);
                    tool.merge(call, data);
                    tool.merge_stream(&stream, data);
                } else {
                    tool.merge(call, data);
                    if !history {
                        tool.record_status();
                    }
                }
            }
            SessionUpdate::Plan(entries) => {
                let Some(card) = plan_card(entries) else {
                    return;
                };
                if self.plan.is_empty() {
                    self.activity.push((self.body.len(), Activity::Plan));
                }
                self.plan = card;
            }
            SessionUpdate::Usage(data) => {
                if let Ok(usage) = ContextUsage::deserialize(data)
                    && usage.size > 0
                {
                    self.step = match self.step {
                        Step::Text | Step::Ready => Step::Ready,
                        _ => Step::Fresh,
                    };
                    self.usage = Some(usage);
                }
                return;
            }
            _ => return,
        }
        self.progress += 1;
    }
}

#[derive(Default)]
pub struct SessionOutput<'a> {
    session: Cow<'a, str>,
    pending: BTreeMap<u64, (String, Option<String>)>,
    earlier_prompts: BTreeSet<u64>,
    options: ModelOptions,
    requested_model: Option<String>,
    autonomous: bool,
    pub turn: TurnOutput,
}

impl<'a> SessionOutput<'a> {
    pub fn new(session: impl Into<Cow<'a, str>>) -> Self {
        Self {
            session: session.into(),
            ..Self::default()
        }
    }

    fn prompting(&self) -> bool {
        self.pending
            .values()
            .any(|(method, _)| method == "session/prompt")
    }

    fn begin_autonomous(&mut self) {
        self.turn.reset(self.selected_model());
        self.autonomous = true;
    }

    fn selected_model(&self) -> Option<SelectedModel> {
        self.options.selected(self.requested_model.as_deref())
    }

    fn configure(&mut self, data: &Value) {
        if self.options.update(data) && self.prompting() {
            self.turn.model = self.selected_model();
        }
    }

    pub fn observe(&mut self, entry: &Entry) {
        self.observe_entry(entry, false);
    }

    fn observe_entry(&mut self, entry: &Entry, config_only: bool) {
        let (sent, raw) = match &entry.record {
            Record::Accepted { action, .. } => (true, &action.raw),
            Record::Inbound { raw, .. } => (false, raw),
            _ => return,
        };
        use Inbound::{Notification, Request, Response};
        match rpc::parse(raw) {
            Some(Request { id, method, params }) if sent => {
                let Some(id) = id.as_u64() else { return };
                if !matches!(method.as_str(), "initialize" | "session/new")
                    && params["sessionId"] != self.session.as_ref()
                {
                    return;
                }
                match method.as_str() {
                    "initialize"
                    | "session/new"
                    | "session/resume"
                    | "session/set_config_option" => {}
                    "session/prompt" if config_only => {
                        self.earlier_prompts.insert(id);
                        return;
                    }
                    _ if config_only => return,
                    "session/prompt" => {
                        if !self.prompting() {
                            self.turn.reset(self.selected_model());
                        }
                        self.turn.step = Step::Fresh;
                    }
                    _ => {}
                }
                let model = (method == "session/set_config_option"
                    && params["configId"] == "model")
                    .then(|| params["value"].as_str().map(str::to_owned))
                    .flatten();
                self.pending.insert(id, (method, model));
            }
            Some(Notification { method, params })
                if !sent
                    && method == "session/update"
                    && !self.turn.dialect.sent_by_subagent(&params["update"]) =>
            {
                match wire::session_update(&params, &self.session) {
                    Some(SessionUpdate::Config(data)) => self.configure(data),
                    Some(tool @ SessionUpdate::Tool(_)) if config_only => {
                        self.turn.update(tool, true, None)
                    }
                    Some(update) if !config_only && (self.autonomous || self.prompting()) => {
                        self.turn.update(update, false, entry.observed_ms);
                        if let Record::Inbound { tool_images, .. } = &entry.record
                            && !tool_images.is_null()
                            && let Ok(row) = serde_json::to_value(&entry.record)
                        {
                            use crate::services::tui_o::{
                                shadow::ShadowProvider, writer::tool_images,
                            };
                            for image in tool_images::extract(ShadowProvider::Antigravity, &row) {
                                if let Some(tool) = self.turn.tools.get_mut(&image.call_id) {
                                    tool.images.push(image);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Some(Response { id, outcome }) if !sent => {
                self.earlier_prompts.remove(&id);
                let pending = self.pending.remove(&id);
                if self.earlier_prompts.is_empty() && !self.prompting() {
                    self.turn.open_tools.clear();
                }
                let Some((method, model)) = pending else {
                    return;
                };
                let Ok(result) = outcome else { return };
                self.requested_model = model.or(self.requested_model.take());
                match method.as_str() {
                    "session/prompt" => {
                        let tokens = TokenUsage::deserialize(&result["usage"]).ok();
                        let stop = wire::parse_stop_reason(&result);
                        self.turn.responses.insert(id, (stop, tokens));
                    }
                    "initialize" => self.turn.dialect = Dialect::of_agent(&result),
                    "session/new" if result["sessionId"] != self.session.as_ref() => {}
                    "session/new" | "session/set_config_option" | "session/resume" => {
                        self.configure(&result)
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}
