use serde_json::Value;
use std::collections::HashSet;

use crate::domain::provider_error::task_complete_error;
use crate::services::agent_protocol::{
    CodexTurnError, NativeTerminalKind, StreamMessage, codex_payload_turn_id, same_codex_turn,
};
use crate::services::provider::ReadOutputResult;

use super::{RelaySuppressionSender, RolloutFinalizePath};
use std::path::Path;
pub(super) mod managed_empty;

/// The restart watcher and session relay consume raw rollout records too.
/// Share the native tail's parser and explicit completion policy without its
/// polling, prompt observation, or heuristic EOF completion.
#[derive(Debug, Default, Clone)]
pub struct RolloutRecordDecoder(RolloutParseState);

impl RolloutRecordDecoder {
    pub fn is_native_record(record: &Value) -> bool {
        matches!(
            record.get("type").and_then(Value::as_str),
            Some(
                "session_meta"
                    | "response_item"
                    | "event_msg"
                    | "item.completed"
                    | "turn.completed"
            )
        )
    }

    pub fn from_reader(reader: impl std::io::BufRead) -> Result<Self, String> {
        replay_captured_reader(reader).map(Self)
    }

    pub fn response(&self) -> &str {
        &self.0.final_text
    }

    pub fn completed_response(mut self) -> Result<String, String> {
        if let Some(error) = &self.0.terminal_error {
            return Err(error.message.clone());
        }
        super::promote_task_complete_fallback_text(&mut self.0);
        if self.0.has_pending_tool_call()
            || !self.0.turn_complete_seen
            || !self.0.saw_assistant_text
            || self.0.dropped_assistant_content
        {
            return Err("captured Codex range has no completed assistant response".into());
        }
        Ok(self.0.final_text)
    }

    pub fn decode(&mut self, record: &Value) -> Option<Vec<StreamMessage>> {
        if record["type"] == "turn_context" {
            self.0.observe_turn_context(&record["payload"]);
            return None;
        }
        if !Self::is_native_record(record) {
            return None;
        }
        if self.0.terminal_error.is_some() {
            let payload = &record["payload"];
            if record["type"] != "event_msg"
                || payload["type"] != "task_started"
                || !codex_payload_turn_id(payload)
                    .is_some_and(|id| self.0.latest_turn.as_deref() != Some(id))
            {
                return Some(Vec::new());
            }
            self.0 = RolloutParseState {
                session_id: self.0.session_id.take(),
                ..RolloutParseState::default()
            };
        }
        let mut messages = decode_rollout_record(record, &mut self.0);
        if let Some(error) = &self.0.terminal_error {
            messages.push(error.clone().into());
            return Some(messages);
        }
        // An agent-message item can finish before the next tool call starts.
        // Only a turn completion witness authorizes this streaming consumer;
        // pending tools may defer that witnessed completion until their output.
        if self.0.turn_complete_seen
            && !self.0.dropped_assistant_content
            && super::explicit_finalize_path(&mut self.0, true).is_some()
        {
            messages.push(StreamMessage::Done {
                result: self.0.final_text.clone(),
                session_id: self.0.session_id.clone(),
            });
        }
        Some(messages)
    }

    pub fn has_started_turn(&self) -> bool {
        self.0.started_turn.is_some()
    }

    pub fn completed_model(&self) -> Option<&str> {
        self.0.turn_model.as_deref().filter(|_| {
            self.0.own_turn_complete_seen
                && self.reading_started_turn()
                && !self.0.mixed_turn
                && !self.0.conflicting_model
        })
    }

    pub fn reading_started_turn(&self) -> bool {
        let started = self.0.started_turn.as_ref().and_then(Option::as_deref);
        same_codex_turn(started, self.0.latest_turn.as_deref())
    }

    pub fn reading_started_turn_named(&self, candidate: &str) -> bool {
        self.reading_started_turn()
            && same_codex_turn(self.0.latest_turn.as_deref(), Some(candidate))
    }
}

/// Detached terminal recovery uses the native parser and its existing fallback
/// text policy. Missing completion/text remains unknown, just as the live
/// explicit-completion schema-drift guard requires.
pub fn recover_captured_rollout_response(bytes: &[u8]) -> Result<String, String> {
    RolloutRecordDecoder::from_reader(bytes)?.completed_response()
}

pub(super) fn task_complete_fallback_supersedes_final_text(
    final_text: &str,
    fallback_text: &str,
) -> bool {
    let streamed = final_text.trim();
    let fallback = fallback_text.trim();
    !streamed.is_empty() && fallback.len() > streamed.len() && fallback.ends_with(streamed)
}

#[derive(Debug, Default, Clone)]
pub(super) struct RolloutParseState {
    pub(super) harvest: crate::services::session_backend::ReadHarvestStats,
    pub(super) session_id: Option<String>,
    pub(super) final_text: String,
    pub(super) saw_assistant_text: bool,
    pub(super) dropped_assistant_content: bool,
    pub(super) lines_read: usize,
    pub(super) bytes_read: u64,
    pub(super) pending_tool_calls: HashSet<String>,
    pub(super) pending_tool_calls_unkeyed: usize,
    pub(super) lifecycle_activity: bool,
    pub(super) turn_complete_seen: bool,
    pub(super) task_complete_fallback_text: Option<String>,
    pub(super) terminal_error: Option<CodexTurnError>,
    pub(super) seen_any_event_msg: bool,
    pub(super) composer_ready_seen: bool,
    pub(super) explicit_composer_ready_seen: bool,
    pub(super) synthetic_composer_ready_seen: bool,
    pub(super) hook_completion_seen: bool,
    pub(super) explicit_completion_missing_text_warned: bool,
    pub(super) agent_message_item_completed_seen: bool,
    pub(super) tmux_session_name: Option<String>,
    pub(super) discord_origin_prompt: Option<String>,
    pub(super) heuristic_finalize_waiting_for_completion_logged: bool,
    pub(super) last_emitted_text_ended_with_newline: Option<bool>,
    /// Byte offset in `final_text` where the most recent message text begins.
    pub(super) last_message_start: usize,
    /// The first `task_started` read and its turn id: the turn this reader follows.
    pub(super) started_turn: Option<Option<String>>,
    /// That turn's own `turn_aborted` record was read.
    pub(super) turn_aborted_seen: bool,
    /// That turn's own `task_complete` was read; `turn_complete_seen` also counts any other turn's.
    pub(super) own_turn_complete_seen: bool,
    /// The fallback body of that turn's own `task_complete`; a Herdr turn ends only on this one.
    pub(super) own_task_complete_fallback_text: Option<String>,
    /// Another turn's terminal before the start or another start before a terminal: no Herdr kind.
    pub(super) mixed_turn: bool,
    /// The most recent `task_started` turn id: the turn a user record read now belongs to.
    pub(super) latest_turn: Option<String>,
    /// A direct input's tail seeded `started_turn` with its native turn before reading.
    pub(super) native_seeded: bool,
    pub(super) managed_turn: Option<String>,
    pub(super) turn_model: Option<String>,
    pub(super) conflicting_model: bool,
}

impl RolloutParseState {
    fn observe_turn_context(&mut self, payload: &Value) {
        if !self.turn_complete_seen
            && started_turn_named_by(self, payload)
            && let Some(model) = payload["model"].as_str().filter(|id| !id.is_empty())
        {
            self.conflicting_model |= self.turn_model.as_deref().is_some_and(|old| old != model);
            self.turn_model = Some(model.to_owned());
        }
    }

    pub(super) fn record(&mut self, line_len: usize) {
        self.lines_read += 1;
        self.bytes_read += line_len as u64;
    }

    pub(super) fn has_pending_tool_call(&self) -> bool {
        !self.pending_tool_calls.is_empty() || self.pending_tool_calls_unkeyed > 0
    }

    pub(super) fn push_message_text(&mut self, text: &str) -> String {
        let chunk = join_streamed_message_boundary(self.last_emitted_text_ended_with_newline, text);
        self.last_message_start = self.final_text.len() + chunk.len() - text.len();
        self.final_text.push_str(&chunk);
        self.last_emitted_text_ended_with_newline = Some(text.ends_with('\n'));
        chunk
    }

    /// Replaces `final_text` from `start` with `text`, keeping message offsets in step.
    pub(super) fn replace_message_text_from(&mut self, start: usize, text: &str) {
        self.final_text.truncate(start);
        self.final_text.push_str(text);
        self.last_message_start = start;
        self.last_emitted_text_ended_with_newline = Some(text.ends_with('\n'));
    }
}

pub(super) fn process_rollout_line_bytes(
    line: &[u8],
    sender: &RelaySuppressionSender<'_>,
    state: &mut RolloutParseState,
) -> bool {
    let Ok(line) = std::str::from_utf8(line) else {
        tracing::debug!("ignoring non-UTF-8 Codex rollout line");
        return false;
    };
    process_rollout_line(line, sender, state)
}

fn process_rollout_line(
    line: &str,
    sender: &RelaySuppressionSender<'_>,
    state: &mut RolloutParseState,
) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(json) = serde_json::from_str::<Value>(trimmed) else {
        tracing::debug!("ignoring malformed Codex rollout line");
        return false;
    };

    state.lifecycle_activity = false;
    let messages = decode_rollout_record(&json, state);
    let emitted = !messages.is_empty();
    for message in messages {
        sender.send(message);
    }
    let activity = emitted || state.lifecycle_activity;
    state.lifecycle_activity = false;
    activity
}

pub(super) fn decode_rollout_record(
    json: &Value,
    state: &mut RolloutParseState,
) -> Vec<StreamMessage> {
    let messages = rollout_messages(json, state);
    observe_rollout_user_prompt(json, state);
    maybe_observe_synthetic_composer_ready(state);
    messages
}

fn rollout_messages(json: &Value, state: &mut RolloutParseState) -> Vec<StreamMessage> {
    match json.get("type").and_then(Value::as_str).unwrap_or("") {
        "session_meta" => session_meta_message(json, state).into_iter().collect(),
        "response_item" => response_item_messages(json, state),
        "event_msg" => event_msg_message(json, state).into_iter().collect(),
        "item.completed" => item_completed_message(json, state).into_iter().collect(),
        "turn.completed" => {
            state.turn_complete_seen = true;
            Vec::new()
        }
        _ => Vec::new(),
    }
}

pub(super) fn observe_rollout_user_prompt(json: &Value, state: &mut RolloutParseState) {
    let Some(tmux_session_name) = state.tmux_session_name.clone() else {
        return;
    };
    let Some((prompt, entry_id, record)) =
        crate::services::tui_prompt_dedupe::extract_codex_rollout_user_prompt_with_evidence(json)
    else {
        return;
    };
    if state
        .discord_origin_prompt
        .as_deref()
        .is_some_and(|expected| {
            crate::services::tui_prompt_dedupe::prompts_match(expected, &prompt)
        })
    {
        crate::services::tui_prompt_dedupe::record_suppressed_discord_origin_prompt(
            "codex",
            &tmux_session_name,
            &prompt,
        );
        // Suppression and the handoff bind are separate; an older record of the same text
        // stays suppressed but leaves the origin for this submission's own record.
        let outcome = crate::services::tui_prompt_dedupe::bind_discord_handoff_record(
            &tmux_session_name,
            &prompt,
            &record,
        );
        managed_empty::bind(state, &record, outcome);
        if outcome != crate::services::tui_prompt_dedupe::BindOutcome::Stale {
            state.discord_origin_prompt = None;
        }
        tracing::debug!(
            tmux_session_name,
            outcome = ?outcome,
            "suppressed Codex launch prompt observed in rollout"
        );
        return;
    }
    // The record names its own turn; without that, the latest `task_started`'s turn.
    let observation = crate::services::tui_prompt_dedupe::observe_codex_record_prompt_at(
        &tmux_session_name,
        &prompt,
        entry_id.as_deref(),
        state.latest_turn.as_deref(),
        &record,
        chrono::Utc::now(),
    );
    tracing::debug!(
        tmux_session_name,
        observation = ?observation,
        entry_id = entry_id.as_deref().unwrap_or(""),
        "observed Codex rollout user prompt"
    );
}

fn session_meta_message(json: &Value, state: &mut RolloutParseState) -> Option<StreamMessage> {
    let session_id = json
        .get("payload")
        .and_then(|payload| payload.get("id"))
        .and_then(Value::as_str)?
        .trim();
    if session_id.is_empty() {
        return None;
    }
    state.session_id = Some(session_id.to_string());
    Some(StreamMessage::Init {
        session_id: session_id.to_string(),
        raw_session_id: None,
    })
}

fn response_item_messages(json: &Value, state: &mut RolloutParseState) -> Vec<StreamMessage> {
    let Some(payload) = json.get("payload") else {
        return Vec::new();
    };
    let kind = payload.get("type").and_then(Value::as_str).unwrap_or("");
    // Assistant text, a tool record or reasoning before this turn's start is a previous turn's tail.
    let content = match kind {
        "message" => payload.get("role").and_then(Value::as_str) == Some("assistant"),
        "function_call" | "custom_tool_call" | "tool_search_call" | "reasoning" => true,
        "function_call_output" | "custom_tool_call_output" | "tool_search_output" => true,
        _ => false,
    };
    state.mixed_turn |= content && state.started_turn.is_none();
    match kind {
        "message" => response_message_items(payload, state),
        "function_call" | "custom_tool_call" | "tool_search_call" => {
            match payload.get("call_id").and_then(Value::as_str) {
                Some(id) if !id.is_empty() => {
                    state.pending_tool_calls.insert(id.to_string());
                }
                _ => {
                    state.pending_tool_calls_unkeyed =
                        state.pending_tool_calls_unkeyed.saturating_add(1);
                }
            }
            state.lifecycle_activity = true;
            tool_call_message(payload).into_iter().collect()
        }
        "function_call_output" | "custom_tool_call_output" | "tool_search_output" => {
            match payload.get("call_id").and_then(Value::as_str) {
                Some(id) if !id.is_empty() => {
                    state.pending_tool_calls.remove(id);
                }
                _ => {
                    state.pending_tool_calls_unkeyed =
                        state.pending_tool_calls_unkeyed.saturating_sub(1);
                }
            }
            state.lifecycle_activity = true;
            tool_result_message(payload).into_iter().collect()
        }
        "reasoning" => {
            state.lifecycle_activity = true;
            vec![StreamMessage::redacted_thinking()]
        }
        _ => Vec::new(),
    }
}

pub(super) fn join_streamed_message_boundary(
    prev_ended_with_newline: Option<bool>,
    text: &str,
) -> String {
    match prev_ended_with_newline {
        None => text.to_string(),
        Some(true) => text.to_string(),
        Some(false) if text.starts_with('\n') => text.to_string(),
        Some(false) => format!("\n\n{text}"),
    }
}

fn response_message_items(payload: &Value, state: &mut RolloutParseState) -> Vec<StreamMessage> {
    if payload.get("role").and_then(Value::as_str) != Some("assistant") {
        return Vec::new();
    }
    let Some(content) = payload.get("content").and_then(Value::as_array) else {
        return Vec::new();
    };
    let commentary_phase = payload.get("phase").and_then(Value::as_str) == Some("commentary");
    content
        .iter()
        .filter_map(|item| {
            let item_type = item.get("type").and_then(Value::as_str);
            if !matches!(item_type, Some("output_text" | "text")) {
                state.dropped_assistant_content = true;
                return None;
            }
            let text = item.get("text").and_then(Value::as_str)?.to_string();
            if text.is_empty() {
                return None;
            }
            let emitted = state.push_message_text(&text);
            if !commentary_phase {
                state.saw_assistant_text = true;
            } else {
                state.lifecycle_activity = true;
            }
            Some(StreamMessage::Text { content: emitted })
        })
        .collect()
}

fn item_completed_message(json: &Value, state: &mut RolloutParseState) -> Option<StreamMessage> {
    let item = json.get("item")?;
    if item.get("type").and_then(Value::as_str) == Some("agent_message") {
        state.agent_message_item_completed_seen = true;
        state.lifecycle_activity = true;
    }
    None
}

pub(super) fn tool_call_message(payload: &Value) -> Option<StreamMessage> {
    let name = payload
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())?;
    let input = payload
        .get("arguments")
        .or_else(|| payload.get("input"))
        .or_else(|| payload.get("action"))
        .map(compact_json_or_string)
        .unwrap_or_else(|| "{}".to_string());
    let tool_use_id = payload
        .get("call_id")
        .or_else(|| payload.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    Some(StreamMessage::ToolUse {
        name: name.to_string(),
        input,
        tool_use_id,
    })
}

pub(super) fn tool_result_message(payload: &Value) -> Option<StreamMessage> {
    let content = payload
        .get("output")
        .or_else(|| payload.get("content"))
        .map(compact_json_or_string)?;
    if content.is_empty() {
        return None;
    }
    let tool_use_id = payload
        .get("call_id")
        .or_else(|| payload.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    Some(StreamMessage::ToolResult {
        content,
        is_error: payload
            .get("is_error")
            .or_else(|| payload.get("isError"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        tool_use_id,
    })
}

fn event_msg_message(json: &Value, state: &mut RolloutParseState) -> Option<StreamMessage> {
    let payload = json.get("payload")?;
    let synthetic = payload
        .get("synthetic")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !synthetic {
        state.seen_any_event_msg = true;
    }
    match payload.get("type").and_then(Value::as_str)? {
        "token_count" => token_count_status(payload),
        "agent_reasoning" => Some(StreamMessage::redacted_thinking()),
        "composer_ready" => {
            state.composer_ready_seen = true;
            if synthetic {
                state.synthetic_composer_ready_seen = true;
            } else {
                state.explicit_composer_ready_seen = true;
            }
            state.lifecycle_activity = true;
            if let Some(tmux_session_name) = state.tmux_session_name.as_deref() {
                crate::services::codex_tui::input::record_rollout_composer_ready(tmux_session_name);
            }
            None
        }
        "task_started" => {
            let turn = codex_payload_turn_id(payload).map(str::to_owned);
            if state.started_turn.is_none() {
                state.started_turn = Some(turn.clone());
            } else if herdr_terminal_kind(state).is_none() {
                // The next turn's head before this turn's terminal.
                state.mixed_turn |= !started_turn_named_by(state, payload);
            }
            if turn.is_some() {
                state.latest_turn = turn;
            }
            state.lifecycle_activity = true;
            None
        }
        "turn_aborted" => {
            // An abort ends this reader's turn only when it and the started turn name the same turn.
            state.turn_aborted_seen |= started_turn_named_by(state, payload);
            state.mixed_turn |= state.started_turn.is_none();
            state.lifecycle_activity = true;
            None
        }
        // Ignore a different named turn; legacy unnamed completion still finishes a body.
        "task_complete"
            if (state.native_seeded
                || state.managed_turn.is_some()
                || state.discord_origin_prompt.is_some())
                && (codex_payload_turn_id(payload).is_some() || !state.saw_assistant_text)
                && !(started_turn_named_by(state, payload)
                    || same_codex_turn(
                        state.managed_turn.as_deref(),
                        codex_payload_turn_id(payload),
                    )) =>
        {
            state.lifecycle_activity = true;
            None
        }
        "task_complete" => {
            let own = started_turn_named_by(state, payload);
            if let Some((message, code)) = task_complete_error(payload) {
                if !state.mixed_turn
                    && !state.turn_aborted_seen
                    && !state.own_turn_complete_seen
                    && (own
                        || same_codex_turn(
                            state.managed_turn.as_deref(),
                            codex_payload_turn_id(payload),
                        ))
                {
                    state.terminal_error = Some(CodexTurnError { message, code });
                    state.own_turn_complete_seen = true;
                    state.turn_complete_seen = true;
                    state.lifecycle_activity = true;
                }
                return None;
            }
            state.turn_complete_seen = true;
            // A previous turn's tail after this turn's input boundary but before its start.
            state.mixed_turn |= state.started_turn.is_none();
            state.own_turn_complete_seen |= own;
            let text = payload
                .get("last_agent_message")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(str::to_owned);
            if own && state.own_task_complete_fallback_text.is_none() {
                state.own_task_complete_fallback_text = text.clone();
            }
            if state.task_complete_fallback_text.is_none() {
                state.task_complete_fallback_text = text;
            }
            None
        }
        _ => {
            state.lifecycle_activity = true;
            None
        }
    }
}

fn started_turn_named_by(state: &RolloutParseState, payload: &Value) -> bool {
    let started = state.started_turn.as_ref().and_then(Option::as_deref);
    same_codex_turn(started, codex_payload_turn_id(payload))
}

/// A Herdr turn's reply takes the fallback body only from its own `task_complete`.
pub(super) fn promote_own_task_complete_fallback_text(state: &mut RolloutParseState) {
    state.task_complete_fallback_text = state.own_task_complete_fallback_text.take();
    super::promote_task_complete_fallback_text(state);
}

/// A Herdr turn's provider terminal: its own abort, else its own completion with no tool left open.
pub(super) fn herdr_terminal_kind(state: &RolloutParseState) -> Option<NativeTerminalKind> {
    if state.mixed_turn {
        return None;
    }
    if state.turn_aborted_seen {
        return Some(NativeTerminalKind::Aborted);
    }
    (state.terminal_error.is_some()
        || (state.own_turn_complete_seen && !state.has_pending_tool_call()))
    .then_some(NativeTerminalKind::Completed)
}

/// A seeded native turn ended: its own abort or completion with no tool open, or a newer turn.
fn native_turn_ended(state: &RolloutParseState) -> bool {
    herdr_terminal_kind(state).is_some()
        || state.latest_turn.as_deref() != state.started_turn.as_ref().and_then(Option::as_deref)
}

/// One EOF of a direct input's tail in its native turn: once that turn ended, the reply ends at the
/// last accepted record through the ordinary `emit_done` guards; otherwise the legacy judgement runs.
pub(super) fn native_turn_eof(
    sender: &RelaySuppressionSender<'_>,
    state: &mut RolloutParseState,
    rollout_path: &Path,
    terminal_range: (u64, Option<&str>, bool),
    accept: &RecordAcceptance<'_>,
) -> Option<ReadOutputResult> {
    accept.own_turn?;
    if !native_turn_ended(state) {
        return None;
    }
    let offset = terminal_range.0.saturating_add(state.bytes_read);
    // An abort or a newer turn closes the turn as a completion would.
    state.turn_complete_seen = true;
    super::promote_task_complete_fallback_text(state);
    let path = if state.saw_assistant_text {
        RolloutFinalizePath::Envelope
    } else {
        RolloutFinalizePath::Heuristic
    };
    emit_done(sender, state, path, rollout_path, offset, terminal_range);
    Some(ReadOutputResult::Completed { offset })
}

/// One EOF of a Herdr turn's tail under settlement: `None` keeps the legacy judgement, `Some(None)`
/// reads on, `Some(Some(_))` ends on the provider's record or, for a dead pane, unconfirmed.
pub(super) fn herdr_eof(
    sender: &RelaySuppressionSender<'_>,
    (state, partial_line): (&mut RolloutParseState, &mut Vec<u8>),
    rollout_path: &Path,
    turn: (u64, Option<&str>),
    accept: &RecordAcceptance<'_>,
    is_alive: &mut dyn FnMut() -> bool,
    wait_for_append: impl FnOnce(),
) -> Option<Option<ReadOutputResult>> {
    let actor = accept.token?;
    let logical = crate::services::provider::herdr_provider_terminal_only(Some(actor))?;
    if let Some(kind) = herdr_terminal_kind(state) {
        let terminal = HerdrTerminal {
            kind,
            actor,
            logical,
        };
        let offset = emit_herdr_terminal(sender, state, terminal, rollout_path, turn);
        return Some(Some(ReadOutputResult::Completed { offset }));
    }
    // The turn's own start is read and nothing ended it: a stop that met it unbound runs now.
    let progress = turn.0.saturating_add(state.bytes_read);
    if let Some(Some(turn_id)) = state.started_turn.as_ref()
        && !state.mixed_turn
        && let Some(herdr) = actor.herdr_interrupt_state()
    {
        herdr.own_start_observed(progress, turn_id);
    }
    if super::try_process_complete_partial_line(partial_line, sender, state, accept) {
        return Some(None);
    }
    let gone = || !is_alive();
    if herdr_replay::take_whole_tail(partial_line, (sender, state), accept, gone) {
        return Some(None);
    }
    // No drain, deadline or idle wait ends a Herdr turn, nor a dead writer once its input went to an
    // execution: the row pass settles that turn.
    let submitted = actor.herdr_interrupt_state().is_some_and(|herdr| {
        let input = herdr.submission.lock().unwrap_or_else(|e| e.into_inner());
        input.execution.is_some()
    });
    if !submitted && !is_alive() {
        let offset = turn.0.saturating_add(state.bytes_read);
        return Some(Some(ReadOutputResult::SessionDied { offset }));
    }
    wait_for_append();
    Some(None)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NextRecord {
    Accept,
    StopBefore,
}

/// The one judgement every complete record passes before the tail accepts it; each stop rule is
/// one predicate in `accept_next_record`, so neither the record loop nor the EOF flush changes.
pub(super) struct RecordAcceptance<'a> {
    token: Option<&'a std::sync::Arc<crate::services::provider::CancelToken>>,
    /// The Codex native turn a direct input's tail answers.
    own_turn: Option<&'a str>,
}

impl<'a> RecordAcceptance<'a> {
    pub(super) fn new(
        token: Option<&'a std::sync::Arc<crate::services::provider::CancelToken>>,
    ) -> Self {
        Self {
            token,
            own_turn: None,
        }
    }

    /// The tail starts inside `own_turn` after its prompt, so that turn is seeded as started.
    pub(super) fn with_own_turn(
        mut self,
        own_turn: Option<&'a str>,
        state: &mut RolloutParseState,
    ) -> Self {
        if let Some(turn) = own_turn {
            state.started_turn = Some(Some(turn.to_owned()));
            state.latest_turn = Some(turn.to_owned());
            state.native_seeded = true;
        }
        self.own_turn = own_turn;
        self
    }

    pub(super) fn accept_next_record(&self, state: &RolloutParseState) -> NextRecord {
        if state.terminal_error.is_some() {
            return NextRecord::StopBefore;
        }
        // A direct input's turn ends at its own terminal or once another turn has started.
        if self.own_turn.is_some() && native_turn_ended(state) {
            return NextRecord::StopBefore;
        }
        // A Herdr turn's reply stops at its terminal record; later lines are another turn's.
        let token = self.token.map(std::sync::Arc::as_ref);
        if crate::services::provider::herdr_provider_terminal_only(token).is_some()
            && herdr_terminal_kind(state).is_some()
        {
            return NextRecord::StopBefore;
        }
        NextRecord::Accept
    }
}

/// The provider terminal a Herdr read ended on and the token that read it.
struct HerdrTerminal<'a> {
    kind: NativeTerminalKind,
    actor: &'a std::sync::Arc<crate::services::provider::CancelToken>,
    logical: String,
}

/// Sends a Herdr turn's provider terminal ending at its record, completion and abort alike, as a
/// typed frame naming the reader's own descriptor; only bridge admission turns it into a Done.
fn emit_herdr_terminal(
    sender: &RelaySuppressionSender<'_>,
    state: &mut RolloutParseState,
    terminal: HerdrTerminal<'_>,
    rollout_path: &Path,
    (source_start, turn_nonce): (u64, Option<&str>),
) -> u64 {
    let complete_record_end = source_start.saturating_add(state.bytes_read);
    if terminal.kind == NativeTerminalKind::Completed && state.terminal_error.is_none() {
        promote_own_task_complete_fallback_text(state);
    }
    let (source_file_dev, source_file_ino) =
        crate::services::provider::cancel_token_claude_interrupt::opened_file_identity(
            state.harvest.source_file.as_ref(),
        );
    sender.send(StreamMessage::CodexTuiTerminalDone {
        error: state.terminal_error.clone(),
        result: state.final_text.clone(),
        session_id: state.session_id.clone(),
        rollout_path: rollout_path.display().to_string(),
        tmux_session_name: terminal.logical,
        turn_nonce: turn_nonce.unwrap_or_default().to_owned(),
        source_start,
        complete_record_end,
        captured_source: Some(crate::services::agent_protocol::CapturedTuiTerminalSource {
            generation_mtime_ns: 0,
            source_file_dev,
            source_file_ino,
            actor: std::sync::Arc::downgrade(terminal.actor),
        }),
        kind: terminal.kind,
    });
    complete_record_end
}

fn maybe_observe_synthetic_composer_ready(state: &mut RolloutParseState) {
    if state.composer_ready_seen || state.has_pending_tool_call() {
        return;
    }
    if !state.turn_complete_seen && !state.agent_message_item_completed_seen {
        return;
    }
    let synthetic = serde_json::json!({
        "type": "event_msg",
        "payload": {
            "type": "composer_ready",
            "synthetic": true,
        },
    });
    let _ = event_msg_message(&synthetic, state);
}

pub(super) fn token_count_status(payload: &Value) -> Option<StreamMessage> {
    let info = payload.get("info")?;
    let last_usage = info.get("last_token_usage");
    let total_usage = info.get("total_token_usage");
    let output_usage = last_usage.or(total_usage);
    let (input_tokens, cache_read_tokens) = match last_usage {
        Some(usage) => {
            let total_input = usage.get("input_tokens").and_then(Value::as_u64);
            let cached_input = usage
                .get("cached_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            (
                total_input.map(|tokens| tokens.saturating_sub(cached_input)),
                (cached_input > 0).then_some(cached_input),
            )
        }
        None => (None, None),
    };
    let output_tokens = output_usage
        .and_then(|usage| usage.get("output_tokens"))
        .and_then(Value::as_u64);
    if input_tokens.is_none() && cache_read_tokens.is_none() && output_tokens.is_none() {
        return None;
    }
    Some(StreamMessage::StatusUpdate {
        model: None,
        cost_usd: None,
        total_cost_usd: None,
        duration_ms: None,
        num_turns: None,
        input_tokens,
        cache_create_tokens: None,
        cache_read_tokens,
        output_tokens,
    })
}

fn compact_json_or_string(value: &Value) -> String {
    value
        .as_str()
        .map(ToString::to_string)
        .unwrap_or_else(|| serde_json::to_string(value).unwrap_or_default())
}

fn replay_captured_reader(reader: impl std::io::BufRead) -> Result<RolloutParseState, String> {
    let mut state = RolloutParseState::default();
    for line in reader.lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let json = serde_json::from_str::<Value>(&line).map_err(|e| e.to_string())?;
        if state.terminal_error.is_none() {
            if json["type"] == "turn_context" {
                state.observe_turn_context(&json["payload"]);
            } else {
                let _ = rollout_messages(&json, &mut state);
            }
        }
    }
    Ok(state)
}

pub(super) fn emit_done(
    sender: &RelaySuppressionSender<'_>,
    state: &mut RolloutParseState,
    finalize_path: RolloutFinalizePath,
    rollout_path: &Path,
    offset: u64,
    terminal_range: (u64, Option<&str>, bool),
) {
    let (source_start, turn_nonce, terminal_range_eligible) = terminal_range;
    let complete_record_end = source_start.saturating_add(state.bytes_read);
    state.harvest.decoded_terminal = finalize_path != RolloutFinalizePath::Heuristic
        && offset == complete_record_end
        && !state.has_pending_tool_call()
        && !state.dropped_assistant_content
        && state.turn_complete_seen;
    tracing::info!(
        rollout_path = %rollout_path.display(),
        offset,
        finalize_path = finalize_path.as_str(),
        session_id = state.session_id.as_deref(),
        lines_read = state.lines_read,
        bytes_read = state.bytes_read,
        source_start,
        complete_record_end,
        saw_assistant_text = state.saw_assistant_text,
        hook_completion_seen = state.hook_completion_seen,
        composer_ready_seen = state.composer_ready_seen,
        final_text_len = state.final_text.len(),
        task_complete_fallback_len = state
            .task_complete_fallback_text
            .as_deref()
            .map(str::len)
            .unwrap_or(0),
        "codex rollout tail emitting Done"
    );
    let identity = state
        .tmux_session_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .zip(turn_nonce.map(str::trim).filter(|value| !value.is_empty()));
    if terminal_range_eligible
        && (state.terminal_error.is_some()
            || (finalize_path != RolloutFinalizePath::Heuristic
                && managed_empty::body_or_verified_empty(state)))
        && offset == complete_record_end
        && complete_record_end > source_start
        && let Some((tmux_session_name, turn_nonce)) = identity
    {
        sender.send(StreamMessage::CodexTuiTerminalDone {
            error: state.terminal_error.clone(),
            result: state.final_text.clone(),
            session_id: state.session_id.clone(),
            rollout_path: rollout_path.display().to_string(),
            tmux_session_name: tmux_session_name.to_string(),
            turn_nonce: turn_nonce.to_string(),
            source_start,
            complete_record_end,
            captured_source: None,
            kind: NativeTerminalKind::Completed,
        });
    } else if let Some(error) = &state.terminal_error {
        sender.send(error.clone().into());
    } else {
        sender.send(StreamMessage::Done {
            result: state.final_text.clone(),
            session_id: state.session_id.clone(),
        });
    }
}

mod herdr_replay;

#[cfg(all(test, unix))]
mod herdr_terminal_tests;

#[cfg(test)]
mod handoff_binding_tests;
