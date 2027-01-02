#[path = "recorded_output.rs"]
mod recorded;
#[path = "tool_card.rs"]
mod tool_card;
pub(crate) use recorded::UNSENT;
pub(super) use recorded::{
    AUTONOMOUS_STOP, PermissionFrames, PromptReader, ROUTINE_ANSWER_RETRY_PROMPT,
    answer_retry_intent, session_start_intent, system_intent, timer_key,
};
pub use recorded::{
    AnswerTimes, RecordedPrompt, RecordedTerminal, prompt_action, prompt_intent, recorded_prompt,
    transcript_start,
};
pub use recorded::{Segments, pending_timer};

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, btree_map};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{Entry, Record};
use crate::domain::message_split::{
    DISCORD_MSG_LIMIT, byte_index_at_discord_message_units, discord_message_units,
};
use crate::domain::tool_summary::{
    class, output_tail, plain_tool_summary, text as safe_text, tool_key,
};
use crate::services::agy_acp::{
    dialect::Dialect,
    model::ModelOptions,
    protocol::{RecordedToolSpan, ToolCall, first_text, native_command_with_exit, tool_ended},
    rpc::{self, Inbound},
    wire::{self, SessionUpdate},
};
pub use crate::services::agy_acp::{model::SelectedModel, wire::StopReason};
use crate::services::tui_o::store::tool_card_switch::Level;
use crate::services::tui_o::writer::{ActivityTools, render_activity_thought};
use crate::services::turn_summary_line::{self, Footer, Model, Outcome, quota::Quota};

fn notice_text(raw: &str) -> String {
    crate::domain::tool_summary::CardText::Permission
        .render(raw, &mut Default::default())
        .replace('@', "@\u{200b}")
        .replace("://", ":/\u{200b}/")
}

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

#[derive(Debug)]
pub(crate) struct ToolEnd {
    position: (usize, u64),
    observed_ms: Option<i64>,
    exit_code: Option<i64>,
    after_stop: bool,
}

#[derive(Debug, Default)]
pub struct Tool {
    pub images: Vec<crate::services::tui_o::writer::tool_images::ToolImage>,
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
    pub(crate) ended: Option<ToolEnd>,
    pub(crate) recorded_status: Option<&'static str>,
    pub(crate) may_still_run: bool,
    background: bool,
    compaction: bool,
    agent: Option<String>,
}

impl Tool {
    fn recorded_span(&self, ordinal: usize, id: &str, started_ms: Option<i64>) -> RecordedToolSpan {
        let elapsed = |from: Option<i64>, to: Option<i64>| {
            to?.checked_sub(from?).filter(|elapsed| *elapsed >= 0)
        };
        let ended = self.ended.as_ref();
        RecordedToolSpan {
            ordinal: Some(ordinal),
            summary: plain_tool_summary(
                self.card_name().unwrap_or_default(),
                &self.summary_input(),
                self.cwd.as_deref(),
            ),
            call_id: id.into(),
            tool_name: class(self.card_name().unwrap_or("Tool").trim()),
            status: self.recorded_status.map(str::to_owned),
            offset_ms: elapsed(started_ms, self.observed_ms),
            exec_ms: elapsed(self.observed_ms, ended.and_then(|end| end.observed_ms))
                .map(i64::unsigned_abs),
            ended: ended.map(|end| end.position),
            exit_code: ended.and_then(|end| end.exit_code),
        }
    }

    fn record_status(
        &mut self,
        position: (usize, u64),
        observed_ms: Option<i64>,
        after_stop: bool,
    ) {
        let before = self.recorded_status;
        self.recorded_status = match (self.recorded_status, self.status.as_deref()) {
            (_, Some("failed")) => Some("failed"),
            (Some(status @ ("failed" | "cancelled")), _) => Some(status),
            (_, Some("canceled" | "cancelled")) => Some("cancelled"),
            (Some("completed"), _) | (_, Some("completed")) => Some("completed"),
            (_, Some("in_progress")) => Some("in_progress"),
            (None, Some("pending")) => Some("pending"),
            (status, _) => status,
        };
        if !tool_ended(self.recorded_status) {
            return;
        }
        let end = self.ended.get_or_insert(ToolEnd {
            position,
            observed_ms,
            exit_code: None,
            after_stop,
        });
        if before != self.recorded_status
            || (end.exit_code.is_none() && self.status.as_deref() == self.recorded_status)
        {
            end.exit_code = self.exit_code;
        }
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

    fn merge_agy(&mut self, raw: &Value) {
        if let Some(summary) = raw["toolSummary"].as_str().filter(|s| !s.trim().is_empty()) {
            self.input
                .insert("toolSummary".into(), wire::bounded(summary).into());
        }
        if let Some(start) = raw["StartLine"].as_u64().filter(|n| *n > 0) {
            self.input.insert("offset".into(), start.into());
        }
        if let Some(end) = raw["EndLine"].as_u64() {
            self.input.insert("EndLine".into(), end.into());
        }
        let lines = |v: &Value| v.as_str().map(|text| "\n".repeat(text.lines().count()));
        let edit = |v: &Value| json!({"old_string":lines(&v["Target"]),"new_string":lines(&v["Replacement"])});
        if let Some(edits) = raw["Edits"].as_array().filter(|a| !a.is_empty()) {
            self.input
                .insert("edits".into(), edits.iter().map(edit).collect());
        }
        for (source, key) in [("Target", "old_string"), ("Replacement", "new_string")] {
            if let Some(text) = lines(&raw[source]) {
                self.input.insert(key.into(), text.into());
            }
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
        self.path = input(&wire::PATH_KEYS).or(self.path.take());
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

    pub fn visible(&self) -> bool {
        !(self.compaction
            || self.name.is_none() && self.steps_only
            || self
                .card_name()
                .is_some_and(|name| tool_key(name) == "update_steps"))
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
    pub notice: bool,
    pub ordinal: usize,
    pub tool_end: Option<usize>,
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
    pub notice_ends: BTreeSet<usize>,
    pub screen_error: Option<&'static str>,
    pub screen_inputs: Vec<u64>,
    pub answered_inputs: BTreeSet<u64>,
    pub opening_answered: bool,
    pub body: String,
    pub activity: Vec<(usize, Activity)>,
    thought_starts: BTreeSet<usize>,
    thought_id: Option<String>,
    pub tools: BTreeMap<String, Tool>,
    pub usage: Option<ContextUsage>,
    claude_quota: Quota,
    claude_fast: bool,
    claude_ultracode: bool,
    pub responses: BTreeMap<u64, (StopReason, Option<TokenUsage>)>,
    pub model: Option<SelectedModel>,
    pub(super) progress: u64,
    pub(super) step: Step,
    pub(super) open_tools: BTreeSet<String>,
    pub dialect: Dialect,
    pub(super) message: Option<String>,
    pub(super) reply_breaks: Vec<usize>,
    pub(super) plan: String,
    completions: Vec<Completion>,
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
    pub fn final_answer_text(&self) -> &str {
        let start = self
            .activity
            .iter()
            .rev()
            .find_map(|(offset, item)| {
                matches!(item, Activity::Tool(_) | Activity::Message).then_some(*offset)
            })
            .unwrap_or(0)
            .min(self.body.len());
        &self.body[start..]
    }

    pub fn compaction_failed(&self) -> bool {
        self.activity.iter().any(|(_, item)| {
            matches!(item, Activity::Tool(id) if self.tools.get(id).is_some_and(|tool| {
                tool.compaction && tool.recorded_status == Some("failed")
            }))
        })
    }

    pub(super) fn screen_call(&mut self, id: String, call: &Value, time: Option<i64>) {
        let name = call["name"].as_str().unwrap_or("Tool");
        let encoded = call["args"]
            .as_str()
            .and_then(|text| serde_json::from_str::<Value>(text).ok());
        let args = encoded.as_ref().unwrap_or(&call["args"]);
        let mut tool = Tool {
            name: Some(wire::bounded(name)),
            observed_ms: time,
            status: Some("in_progress".into()),
            ..Tool::default()
        };
        match name {
            "run_command" => tool.command = args["CommandLine"].as_str().map(wire::bounded),
            "read_file" => tool.path = args["Path"].as_str().map(wire::bounded),
            _ => {}
        }
        if matches!(name, "run_command" | "read_file") {
            tool.merge_agy(args);
        }
        self.activity
            .push((self.body.len(), Activity::Tool(id.clone())));
        tool.record_status((self.activity.len(), self.progress), time, false);
        self.tools.insert(id, tool);
    }

    pub(super) fn screen_result(
        &mut self,
        id: &str,
        exit: Option<i64>,
        status: &'static str,
        time: Option<i64>,
    ) {
        if let Some(tool) = self.tools.get_mut(id) {
            tool.exit_code = exit;
            tool.status = Some(status.into());
            tool.record_status((self.activity.len(), self.progress), time, false);
        }
    }

    pub fn recorded_tool_spans(&self, started_ms: Option<i64>) -> Vec<RecordedToolSpan> {
        if self.dialect.streams() {
            return Vec::new();
        }
        self.spans(started_ms, false)
    }

    pub fn live_tool_spans(&self, started_ms: i64) -> Vec<RecordedToolSpan> {
        self.spans(Some(started_ms), true)
    }

    pub fn running_tool(&self) -> Option<(String, Option<i64>)> {
        self.activity.iter().rev().find_map(|(_, activity)| {
            let Activity::Tool(id) = activity else {
                return None;
            };
            let tool = self.tools.get(id)?;
            (tool.visible() && !tool_ended(tool.recorded_status)).then(|| {
                let name = class(tool.card_name().unwrap_or("Tool").trim());
                (name, tool.observed_ms)
            })
        })
    }

    fn spans(&self, started_ms: Option<i64>, visible_only: bool) -> Vec<RecordedToolSpan> {
        self.activity
            .iter()
            .enumerate()
            .filter_map(|(ordinal, (_, activity))| {
                let Activity::Tool(id) = activity else {
                    return None;
                };
                let tool = self.tools.get(id)?;
                (!visible_only || tool.visible())
                    .then(|| tool.recorded_span(ordinal, id, started_ms))
            })
            .collect()
    }

    pub fn recorded_thoughts(&self) -> Vec<usize> {
        if self.dialect.streams() {
            return Vec::new();
        }
        let mut previous = None;
        let mut thoughts = Vec::new();
        for (ordinal, (offset, activity)) in self.activity.iter().enumerate() {
            let block = matches!(activity, Activity::Thought(_)).then_some(offset);
            if block.is_some() && block != previous {
                thoughts.push(ordinal);
            }
            previous = block;
        }
        thoughts
    }

    pub fn token_usage(&self) -> Option<crate::domain::token_usage::TurnTokenUsage> {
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

    fn reset(&mut self) {
        self.tools.retain(|id, _| self.open_tools.contains(id));
        *self = Self {
            tools: std::mem::take(&mut self.tools),
            open_tools: std::mem::take(&mut self.open_tools),
            claude_quota: self.claude_quota,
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

    pub(super) fn left_background(&self) -> bool {
        self.waiting()
            && self.open_tools.iter().all(|open| {
                let started = self.activity.iter().find_map(|(at, item)| match item {
                    Activity::Tool(id) if id == open => Some(*at),
                    _ => None,
                });
                started.is_none_or(|at| !self.body[at..].trim().is_empty())
            })
    }

    fn timer_ready(&self) -> bool {
        self.waiting() && self.open_tools.iter().all(|id| self.schedule(id))
    }

    pub(super) fn has_open_tool(&self) -> bool {
        !self.open_tools.is_empty()
    }

    pub fn reply_text(&self, start: usize, end: usize) -> Cow<'_, str> {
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

    pub fn continues_thought(&self, ordinal: usize) -> bool {
        let Some([(before, Activity::Thought(_)), (at, Activity::Thought(_))]) = ordinal
            .checked_sub(1)
            .and_then(|previous| self.activity.get(previous..=ordinal))
        else {
            return false;
        };
        before == at && !self.thought_starts.contains(&ordinal)
    }

    pub fn activity_text(&self, ordinal: usize, level: Level) -> Option<String> {
        let (_, item) = self.activity.get(ordinal)?;
        match item {
            Activity::Thought(text) => {
                let mut block = text.clone();
                for (next, (_, item)) in self.activity.iter().enumerate().skip(ordinal + 1) {
                    let Activity::Thought(chunk) = item else {
                        break;
                    };
                    if !self.continues_thought(next) {
                        break;
                    }
                    block.push_str(chunk);
                }
                render_activity_thought(&block, self.dialect.streams())
                    .into_iter()
                    .next()
            }
            Activity::Message => None,
            Activity::Plan => Some(self.plan.clone()),
            Activity::Tool(id) => {
                let tool = self.tools.get(id).filter(|tool| tool.visible())?;
                let mut cards = ActivityTools::new(self.dialect == Dialect::Claude, level);
                tool.card(&mut cards, self.dialect, id);
                Some(cards.render(true))
            }
        }
    }

    pub fn render_with_speech(
        &self,
        (finished, cut): (bool, usize),
        posted: &BTreeSet<usize>,
        display: impl Fn(usize) -> (Level, bool),
        join: impl Fn(usize, usize, bool) -> bool,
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
        let mut rendered = Vec::new();
        let mut spoken = 0;
        let mut activity = self.activity.iter().enumerate().peekable();
        while let Some((ordinal, (body_offset, item))) = activity.next() {
            if *body_offset > spoken {
                rendered.extend(say(ordinal, spoken, *body_offset));
                spoken = *body_offset;
            }
            let mut tool_end = None;
            let payloads = match item {
                Activity::Thought(text) => {
                    let mut block = text.clone();
                    while let Some((next, (next_offset, Activity::Thought(chunk)))) =
                        activity.peek()
                    {
                        if next_offset != body_offset
                            || *next == cut
                            || self.thought_starts.contains(next)
                        {
                            break;
                        }
                        block.push_str(chunk);
                        activity.next();
                    }
                    if !finished && *body_offset == self.body.len() && activity.peek().is_none() {
                        break;
                    }
                    render_activity_thought(&block, self.dialect.streams())
                }
                Activity::Message => Vec::new(),
                Activity::Plan => vec![self.plan.clone()],
                Activity::Tool(id) => {
                    let Some(tool) = self.tools.get(id).filter(|t| t.visible()) else {
                        continue;
                    };
                    let pending = |t: &Tool| {
                        !finished
                            && t.card_name().is_none()
                            && t.title.as_deref().is_none_or(str::is_empty)
                    };
                    if pending(tool) {
                        return rendered;
                    }
                    let (level, posted) = display(ordinal);
                    let mut cards = ActivityTools::new(self.dialect == Dialect::Claude, level);
                    let mut may_still_run = tool.may_still_run;
                    tool.card(&mut cards, self.dialect, id);
                    while !cards.full()
                        && let Some(&(next, (offset, Activity::Tool(id)))) = activity.peek()
                        && offset == body_offset
                    {
                        if let Some(other) = self.tools.get(id).filter(|t| t.visible()) {
                            if pending(other) {
                                break;
                            }
                            other.card(&mut cards, self.dialect, id);
                            let fits = !self.dialect.streams()
                                || cards.fits(tool.observed_ms, other.observed_ms);
                            if !join(ordinal, next, fits) {
                                cards.pop();
                                break;
                            }
                            may_still_run |= other.may_still_run;
                            tool_end = Some(next);
                        }
                        activity.next();
                    }
                    let mut payload = cards.render(posted);
                    if payload.is_empty() {
                        continue;
                    }
                    if may_still_run {
                        payload.push_str("\n-# 답변을 멈췄어요. 이 명령은 남아 있을 수 있어요.");
                    }
                    vec![payload]
                }
            };
            rendered.extend(payloads.into_iter().enumerate().map(|(piece, payload)| {
                RenderedActivity {
                    notice: false,
                    ordinal,
                    tool_end,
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

    pub fn stream_quota(
        &self,
        (provider, profile): (&str, Option<&str>),
        channel: u64,
        now: DateTime<Utc>,
    ) -> Option<Quota> {
        use turn_summary_line::quota;
        if provider == Dialect::Claude.id() {
            quota::claude_footer(
                channel,
                Some(quota::Selected::Before(now)),
                profile,
                self.claude_quota.current(now),
                now,
            )
        } else if provider == Dialect::Codex.id() {
            quota::verified_codex_quota(profile?, now)
        } else {
            None
        }
    }

    pub fn summary_footer(
        &self,
        outcome: Outcome,
        elapsed_ms: Option<u64>,
        started: Option<DateTime<Utc>>,
        ended: Option<DateTime<Utc>>,
        quota: Option<Quota>,
    ) -> String {
        let model = self.model.as_ref();
        let claude = self.dialect == Dialect::Claude;
        let claude_name = model
            .filter(|m| claude && m.id.starts_with("claude-"))
            .map(|m| turn_summary_line::claude_model_name(&m.id));
        let name = claude_name.as_deref().or_else(|| {
            model.map(|model| match model.name.as_deref() {
                Some(name) if self.dialect != Dialect::Codex && !name.trim().is_empty() => name,
                _ => model.id.as_str(),
            })
        });
        let effort = model.and_then(|model| model.effort.as_deref());
        let usage = self.usage.as_ref().map(|u| (u.used.into(), u.size));
        let delegated = outcome == Outcome::Cancelled
            && self.tools.iter().any(|(id, tool)| {
                let child = match self.dialect {
                    Dialect::Claude => matches!(tool.name.as_deref(), Some("Task" | "Agent")),
                    Dialect::Codex => {
                        id.starts_with("subagent:") && tool.name.as_deref() == Some("spawn_agent")
                    }
                    _ => false,
                };
                child
                    && (tool.background
                        || tool.status.as_deref() == Some("in_progress")
                        || tool.ended.as_ref().is_some_and(|end| end.after_stop))
            });
        let notice = delegated.then(|| turn_summary_line::cancelled_with_delegation(None, true));
        Footer {
            cancelled_notice: notice.as_deref(),
            elapsed_ms,
            started,
            ended,
            model: Model {
                name,
                effort: if claude {
                    effort.and_then(turn_summary_line::quota::claude_effort)
                } else {
                    effort
                },
                fast: self.claude_fast,
                ultracode_requested: self.claude_ultracode,
            },
            quota,
            ..Default::default()
        }
        .render_with_usage(outcome, usage)
    }

    #[cfg(feature = "test-support")]
    pub fn observe_update_for_test(&mut self, update: &Value) {
        let params = json!({"sessionId":"session","update":update});
        let change = wire::session_update(&params, "session").unwrap();
        self.update(change, Phase::Live, None, update["messageId"].as_str());
    }

    fn update(
        &mut self,
        update: SessionUpdate<'_>,
        phase: Phase,
        observed_ms: Option<i64>,
        message_id: Option<&str>,
    ) {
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
                if self.dialect == Dialect::Codex && self.thought_id.as_deref() != message_id {
                    self.thought_starts.insert(self.activity.len());
                    self.thought_id = message_id.map(str::to_owned);
                }
                self.activity
                    .push((self.body.len(), Activity::Thought(text)));
            }
            SessionUpdate::Subagent(data) if self.dialect == Dialect::Codex => {
                if let Some(call) = self.subagent_call(data, phase) {
                    self.update(SessionUpdate::Tool(&call), phase, observed_ms, None);
                }
            }
            SessionUpdate::Tool(data) => {
                let history = phase == Phase::History;
                let new_call = data["sessionUpdate"] == "tool_call";
                if new_call && self.step == Step::Ready {
                    self.step = Step::Fresh;
                }
                let mut call = ToolCall::from_update(data);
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
                if self.dialect.streams() {
                    let exit = &data["_meta"]["terminal_exit"];
                    if self.dialect == Dialect::Codex
                        && exit["terminal_id"] == call.id
                        && exit["exit_code"].is_number()
                    {
                        call.raw_output = exit;
                    }
                    let launched = self.dialect.launched_input(call.raw_input);
                    if let Some(input) = &launched {
                        call.raw_input = input;
                    }
                    tool.merge(call, data);
                    tool.merge_stream(&call, data);
                    tool.compaction |= wire::starts_compaction(data);
                    tool.background |= wire::launches_subagent(data);
                    if tool.background
                        && let Some(text) = data["content"][0]["content"]["text"].as_str()
                        && let Some((_, rest)) = text.split_once("agentId: ")
                    {
                        tool.agent = rest.split_whitespace().next().map(str::to_owned);
                    }
                    if self.dialect == Dialect::Codex
                        && call.title == Some("spawnAgent")
                        && call.kind == Some("other")
                    {
                        tool.name = Some("spawn_agent".into());
                    }
                    if self.dialect == Dialect::Claude
                        && !history
                        && tool_progress
                        && call.status == Some("failed")
                        && [
                            &data["_meta"]["claudeCode"]["toolResponse"]["message"],
                            &data["content"][0]["content"]["text"],
                            call.raw_output,
                        ]
                        .into_iter()
                        .filter_map(Value::as_str)
                        .any(|s| {
                            s.trim_start_matches("Permission denied: ").starts_with(
                                "A built-in Claude Code safety check denied this command",
                            )
                        })
                    {
                        let command = tool
                            .input
                            .get("command")
                            .and_then(Value::as_str)
                            .or(tool.command.as_deref())
                            .filter(|s| s.chars().count() <= 900 && !s.contains('`'))
                            .map(notice_text)
                            .map(|s| format!("`{}`", s.replace(['\n', '\r'], " ")))
                            .unwrap_or_else(|| "(명령 내용을 확인할 수 없어요)".into());
                        self.body.push_str(&format!(
                            "\nClaude가 안전 검사에서 다음 명령을 거절했어요. {command}\n"
                        ));
                    }
                } else {
                    tool.merge_agy(call.raw_input);
                    tool.merge(call, data);
                }
                if !history {
                    tool.record_status(
                        (self.activity.len(), self.progress),
                        observed_ms,
                        self.dialect.streams() && phase == Phase::AfterStop,
                    );
                }
                if phase == Phase::Live
                    && self.dialect == Dialect::Claude
                    && tool.name.as_deref() == Some("TaskStop")
                    && tool.status.as_deref() == Some("completed")
                    && let Some(stopped) = tool.input.get("task_id").cloned()
                {
                    for tool in self.tools.values_mut() {
                        tool.background &= tool.agent.as_deref() != stopped.as_str();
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    History,
    Live,
    AfterStop,
}

pub const COMPLETION_ORDINAL: usize = 1 << 31;

#[derive(Debug)]
struct Completion {
    id: String,
    call: Option<String>,
    result: Option<String>,
    label: String,
    status: String,
    at: usize,
}

impl TurnOutput {
    pub fn completion_cards(&self) -> impl DoubleEndedIterator<Item = (usize, RenderedActivity)> {
        use crate::services::tui_task_card as card;

        self.completions.iter().enumerate().map(|(index, done)| {
            let ending = match done.status.as_str() {
                "completed" if done.label.starts_with(card::MONITOR) => "stream ended",
                "failed" if done.label.starts_with(card::MONITOR) => "script failed",
                status => status,
            };
            let summary = format!("{} {ending}", done.label);
            let mut payload = card::footer_marker(card::notice_title(&done.status, &summary));
            if let Some(result) = &done.result {
                let whole = format!("{payload}\n{}", fenced(result));
                let over = discord_message_units(&whole).saturating_sub(DISCORD_MSG_LIMIT);
                let cut = byte_index_at_discord_message_units(result, over + over.min(1));
                payload = format!("{payload}\n{}", fenced(&result[cut..]));
            }
            (
                done.at,
                RenderedActivity {
                    ordinal: COMPLETION_ORDINAL + index,
                    piece: 0,
                    body_offset: 0,
                    notice: false,
                    tool_end: None,
                    payload,
                },
            )
        })
    }

    fn task_label(&self, update: &Value) -> Option<String> {
        use crate::domain::tool_summary::description_text;
        use crate::services::tui_task_card as card;

        let (kind, name) = match update["taskType"].as_str()? {
            "shell" => (card::BACKGROUND_COMMAND, self.command_name(update)),
            "monitor" => (card::MONITOR, self.command_name(update)),
            "workflow" => (
                card::WORKFLOW,
                update["description"]
                    .as_str()
                    .and_then(|text| description_text(text, true))
                    .unwrap_or_else(|| card::WORKFLOW_LABEL.into()),
            ),
            _ => return None,
        };
        Some(format!(r#"{kind} "{name}""#))
    }

    fn command_name(&self, update: &Value) -> String {
        use crate::domain::tool_summary::{description_text, program_name};

        let tool = update["toolCallId"]
            .as_str()
            .and_then(|id| self.tools.get(id))
            .filter(|tool| matches!(tool.name.as_deref(), Some("Bash" | "Monitor")));
        let input = |key: &str| tool?.input.get(key)?.as_str();
        input("description")
            .and_then(|text| description_text(text, true))
            .or_else(|| program_name(input("command").or_else(|| update["name"].as_str())?))
            .unwrap_or_else(|| crate::services::tui_task_card::BACKGROUND_COMMAND_LABEL.into())
    }
}

fn fenced(text: &str) -> String {
    format!("```\n{text}\n```")
}

#[derive(Default)]
pub struct SessionOutput<'a> {
    session: Cow<'a, str>,
    pending: BTreeMap<u64, (String, Option<String>)>,
    earlier_prompts: BTreeSet<u64>,
    options: ModelOptions,
    requested_model: Option<String>,
    autonomous: bool,
    tasks: BTreeMap<String, String>,
    open_tasks: BTreeSet<String>,
    outputs: BTreeMap<String, String>,
    completions: Vec<Completion>,
    history_reply: bool,
    answer_retry: bool,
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

    fn opens_reply(&self, params: &Value) -> bool {
        let output = &self.turn;
        !output.dialect.sent_by_subagent(&params["update"])
            && match wire::session_update(params, &self.session) {
                Some(SessionUpdate::Text(text, _) | SessionUpdate::Thought(text)) => {
                    !text.is_empty()
                }
                Some(SessionUpdate::Tool(call)) if call["sessionUpdate"] == "tool_call" => {
                    let id = call["toolCallId"].as_str().unwrap_or_default();
                    !id.is_empty() && !output.open_tools.contains(id)
                }
                _ => false,
            }
    }

    fn command_output(&mut self, update: &Value) {
        const KEPT: usize = 4096;
        let Some(call) = update["toolCallId"].as_str() else {
            return;
        };
        if let Some(text) = self.turn.dialect.command_output(update) {
            let kept = self.outputs.entry(call.to_owned()).or_default();
            kept.push_str(text);
            let cut = kept.ceil_char_boundary(kept.len().saturating_sub(KEPT));
            kept.drain(..cut);
        }
        if wire::tool_open(false, update["status"].as_str()) != Some(false) {
            return;
        }
        let output = self.outputs.remove(call);
        let mut done = self.turn.completions.iter_mut();
        let Some(done) = done.find(|done| done.call.as_deref() == Some(call)) else {
            return;
        };
        let Some(tail) = output.and_then(|output| output_tail(&output)) else {
            return;
        };
        let tail = tail.replace("```", "`\u{200b}``");
        if self.autonomous && self.turn.body.is_empty() {
            self.turn.body = fenced(&tail);
        } else {
            done.result = Some(tail);
        }
    }

    fn ends_command(&self, update: &Value) -> bool {
        let ended = self.turn.dialect.task(update);
        ended.is_some_and(|(id, open)| !open && self.runs_command(id))
    }

    fn runs_command(&self, id: &str) -> bool {
        let label = self.tasks.get(id);
        label.is_some_and(|label| {
            label.starts_with(crate::services::tui_task_card::BACKGROUND_COMMAND)
        })
    }

    fn begin_autonomous(&mut self) {
        self.reset_turn();
        self.autonomous = true;
    }

    fn background(&mut self, update: &Value, phase: Phase) {
        let dialect = self.turn.dialect;
        let Some((id, open)) = dialect.task(update) else {
            return;
        };
        if open {
            if dialect.turn_task(update).is_none() {
                self.open_tasks.insert(id.to_owned());
            }
            if update["sessionUpdate"] == "async_task_spawned"
                && let Some(label) = self.turn.task_label(update)
            {
                self.tasks.insert(id.to_owned(), label);
            }
            return;
        }
        self.open_tasks.remove(id);
        let Some(status) = update["state"].as_str() else {
            return;
        };
        let Some(label) = self.tasks.remove(id) else {
            if status != "stopped"
                && let Some(done) = self
                    .completions
                    .iter_mut()
                    .chain(&mut self.turn.completions)
                    .find(|done| done.id == id && done.status == "stopped")
            {
                status.clone_into(&mut done.status);
            }
            return;
        };
        let live = phase != Phase::History;
        let shown = !dialect.speaks_after_task()
            && self.turn.activity.iter().any(
                |(_, item)| matches!(item, Activity::Tool(tool) if update["toolCallId"] == tool.as_str()),
            );
        if shown || !live && !dialect.speaks_after_task() {
            return;
        }
        let at = if live { self.turn.activity.len() } else { 0 };
        let done = Completion {
            id: id.to_owned(),
            call: update["toolCallId"].as_str().map(str::to_owned),
            result: None,
            label,
            status: status.to_owned(),
            at,
        };
        if live {
            self.turn.completions.push(done);
        } else if self.earlier_prompts.is_empty() && !self.history_reply {
            self.completions.push(done);
        }
    }

    fn reset_turn(&mut self) {
        self.turn.reset();
        self.answer_retry = false;
        self.turn.completions.append(&mut self.completions);
        self.select_model();
    }

    fn select_model(&mut self) {
        self.turn.model = self.options.selected(
            self.turn.dialect.effort_config(),
            self.requested_model.as_deref(),
        );
        if self.turn.dialect == Dialect::Claude {
            self.turn.claude_fast = self.options.runs("fast", &json!("on"));
            self.turn.claude_ultracode = self.options.runs("ultracode", &json!("on"));
        }
    }

    fn configure(&mut self, data: &Value) {
        if self.options.update(data) && (self.autonomous || self.prompting()) {
            self.select_model();
        }
    }

    pub fn observe(&mut self, entry: &Entry) {
        self.observe_entry(entry, Phase::Live);
    }

    fn request_params(&self, mut params: Value, observed_ms: Option<i64>) -> Value {
        if self.turn.dialect == Dialect::Codex
            && let Some(id) = params["sessionId"].as_str()
            && self.turn.open_tools.contains(&format!("subagent:{id}"))
        {
            params["sessionId"] = self.session.as_ref().into();
        }
        if params["sessionId"] == *self.session
            && !wire::names_tool(&params)
            && let Some(id) = params["toolCall"]["toolCallId"].as_str()
            && let Some(tool) = self.turn.tools.get(id)
        {
            let kind = tool.kind.as_deref().filter(|kind| *kind != "switch_mode");
            let name = tool.name.as_deref().or(tool.kind.as_deref());
            params["toolCall"]["kind"] = kind.into();
            params["_meta"]["claudeCode"]["toolName"] = name.into();
        }
        wire::with_deadline(params, observed_ms)
    }

    fn observe_entry(&mut self, entry: &Entry, phase: Phase) {
        let config_only = phase == Phase::History;
        let (sent, raw, action_key) = match &entry.record {
            Record::Accepted { action, .. } => (true, &action.raw, Some(action.key.as_str())),
            Record::Inbound { raw, .. } => (false, raw, None),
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
                        self.history_reply = false;
                        self.completions.clear();
                        self.earlier_prompts.insert(id);
                        return;
                    }
                    _ if config_only => return,
                    "session/prompt"
                        if action_key.is_some_and(|key| key.ends_with(":answer-retry")) =>
                    {
                        let cut = self
                            .turn
                            .activity
                            .last()
                            .map_or(0, |(offset, _)| *offset)
                            .min(self.turn.body.len());
                        self.turn.body.truncate(cut);
                        self.turn.reply_breaks.retain(|offset| *offset <= cut);
                        self.turn.notice_ends.retain(|offset| *offset <= cut);
                        self.turn.message = None;
                        if !self.turn.body.is_empty() && !self.turn.body.ends_with('\n') {
                            self.turn.body.push('\n');
                        }
                        self.turn
                            .body
                            .push_str(turn_summary_line::ROUTINE_ANSWER_RETRYING_NOTICE);
                        self.turn.body.push('\n');
                        let end = self.turn.body.len();
                        self.turn.activity.push((end, Activity::Message));
                        self.turn.progress = self.turn.progress.saturating_add(1);
                        self.answer_retry = true;
                        self.turn.step = Step::Fresh;
                    }
                    "session/prompt" => {
                        if !self.prompting() {
                            self.reset_turn();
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
                    && method == "quota/status_update"
                    && self.turn.dialect == Dialect::Claude =>
            {
                if let Some(quota) = Quota::from_claude_status(&params, Utc::now()) {
                    self.turn.claude_quota = quota;
                }
            }
            Some(Notification { method, params }) if !sent && method == "session/update" => {
                let (dialect, update) = (self.turn.dialect, &params["update"]);
                if dialect.sent_by_subagent(update) {
                    if phase == Phase::Live
                        && let Some(worker) = dialect.handed_back(update)
                        && let Some(tool) = self.turn.tools.get_mut(worker)
                    {
                        tool.background = false;
                    }
                    return;
                }
                if params["sessionId"] == self.session.as_ref() {
                    if config_only && dialect == Dialect::Claude && self.earlier_prompts.is_empty()
                    {
                        if self.opens_reply(&params) {
                            self.history_reply = true;
                            self.completions.clear();
                        } else if dialect.turn_task(update) == Some(false)
                            || dialect.turn_over(update)
                        {
                            self.history_reply = false;
                        }
                    }
                    self.background(update, phase);
                    self.command_output(update);
                }
                match wire::session_update(&params, &self.session) {
                    Some(SessionUpdate::Config(data)) => self.configure(data),
                    Some(tool @ SessionUpdate::Tool(_)) if config_only => {
                        self.turn.update(tool, phase, None, None)
                    }
                    Some(SessionUpdate::Tool(_) | SessionUpdate::Subagent(_))
                        if !config_only && self.answer_retry => {}
                    Some(update) if !config_only && (self.autonomous || self.prompting()) => {
                        let message = params["update"]["messageId"].as_str();
                        self.turn.update(update, phase, entry.observed_ms, message);
                        if let Record::Inbound { tool_images, .. } = &entry.record
                            && !tool_images.is_null()
                        {
                            use crate::services::tui_o::writer::tool_images::recorded;
                            for image in recorded(tool_images) {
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
