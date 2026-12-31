use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::input_notices::NoticeOrigin;
use super::pieces::{Derived, Disposed, PieceWork};
use super::progress::{TurnInfo, stop_notice};
use crate::domain::provider_error::{FailureCause, FailureEvidence, claude_failure};
use crate::services::codex_tui::rollout_index::summary_context;
use crate::services::tui_o::shadow::capture::same_file;
use crate::services::tui_o::shadow::identity::UnitContent;
use crate::services::tui_o::shadow::{
    CODEX_BODYLESS_ABORT_VERSION, CODEX_ERROR_FOOTER_VERSION, ShadowProvider, SourceId,
    TURN_SUMMARY_SUFFIX, UnitKey, UnitKind,
};
use crate::services::tui_o::store::ledger::exclusion_reason::TURN_SUMMARY_REPLACED;
use crate::services::tui_prompt_dedupe::{
    binding_context::verified_codex_execution_root, binding_events as p5,
};
use crate::services::tui_turn_state::CodexChildren;
use crate::services::turn_summary_line::{
    Footer, Model, Outcome, cancelled_with_delegation, claude_model_name, codex_terminal_notice,
    model_name, quota, recovery, reset_notice,
};

use super::translate::Thoughts;

pub const TURN_SUMMARY_OPEN: &str = "turn_summary_open";

pub struct SummaryInputs {
    pub turn_marks: BTreeSet<String>,
    pub disposed: BTreeSet<u64>,
    pub context_window: Option<u64>,
}

pub(super) struct TurnSummaryRun {
    pub(super) starting: Option<i64>,
    pub(super) finished: Option<super::pieces::FinishedAnswer>,
    turn_marks: Box<[Box<str>]>,
    disposed: Disposed,
    context_window: Option<u64>,
    pub(super) codex_profile_for_sessions: fn(&Path) -> Option<String>,
    pub(super) codex_subscription_check: fn(&str) -> bool,
    channel: u64,
    provider: ShadowProvider,
    open: Option<Turn>,
    parked: HashMap<PathBuf, Turn>,
    current_source: Option<SourceId>,
    codex_children: CodexChildren,
    pending_codex_model: Option<(String, summary_context::CodexModel)>,
}

#[derive(Default)]
struct Turn {
    through_ms: Option<i64>,
    answer: Option<(UnitKey, u32, String)>,
    claude_children: crate::services::claude_tui::activity::Children,
    stopped_with_children: bool,
    thoughts: Thoughts,
    info: TurnInfo,
    id: Option<String>,
    execution_nonce: Option<String>,
    first: Option<UnitKey>,
    eligible: bool,
    failure: Option<FailureEvidence>,
}

fn codex_footer_root(
    channel: u64,
    source: &SourceId,
    started: DateTime<Utc>,
    origin: &NoticeOrigin,
) -> Option<PathBuf> {
    if &origin.record.source != source || origin.binding_seq == 0 {
        return None;
    }
    let records = p5::records_strict(channel).ok()?.ok()?;
    let current = records.iter().rev().find(|event| match &event.new {
        p5::BindingTarget::Source(bound) | p5::BindingTarget::Resolved { source: bound, .. } => {
            same_file(bound, source)
        }
        p5::BindingTarget::Pending {
            payload_session_id, ..
        } => payload_session_id == &source.session_id,
        p5::BindingTarget::Rejected { .. } => false,
    })?;
    verified_codex_execution_root(
        channel,
        &source.path,
        (&current.tmux_session, current.execution_nonce.as_deref()?),
        started,
    )
}

impl TurnSummaryRun {
    pub(super) fn info(&self) -> Option<TurnInfo> {
        Some(self.open.as_ref()?.info.clone())
    }

    pub(super) fn clear_answer(&mut self) {
        if let Some(turn) = &mut self.open {
            turn.answer = None;
        }
    }

    pub(super) fn body(&mut self, key: &UnitKey, content: &UnitContent, count: usize) {
        if key.kind == UnitKind::Body
            && let Some(turn) = &mut self.open
            && turn.eligible
        {
            turn.answer = match content {
                UnitContent::Payload(text) if count > 0 => {
                    Some((key.clone(), (count - 1) as u32, text.clone()))
                }
                _ => None,
            };
        }
    }

    pub(super) fn current_thoughts(&mut self) -> Option<&mut Thoughts> {
        self.open
            .as_mut()
            .filter(|t| t.eligible && t.info.source == self.current_source)
            .map(|t| &mut t.thoughts)
    }

    pub(super) fn thoughts(&mut self) -> impl Iterator<Item = &mut Thoughts> {
        self.open
            .iter_mut()
            .chain(self.parked.values_mut())
            .map(|turn| &mut turn.thoughts)
    }

    pub(super) fn new(
        channel: u64,
        provider: ShadowProvider,
        turn_marks: BTreeSet<String>,
        disposed: Disposed,
        context_window: Option<u64>,
    ) -> Self {
        Self {
            starting: None,
            finished: None,
            turn_marks: turn_marks.into_iter().map(String::into_boxed_str).collect(),
            disposed,
            context_window,
            codex_profile_for_sessions: |_| None,
            codex_subscription_check: |_| false,
            channel,
            provider,
            open: None,
            parked: HashMap::new(),
            current_source: None,
            codex_children: CodexChildren::default(),
            pending_codex_model: None,
        }
    }

    pub(super) fn enter(&mut self, source: &SourceId) {
        if self.current_source.as_ref() == Some(source) {
            return;
        }
        self.pending_codex_model = None;
        self.codex_children = CodexChildren::default();
        let previous = self.current_source.replace(source.clone());
        if self.provider == ShadowProvider::Claude
            && let Some(previous) = previous
        {
            let resumed = self.parked.remove(&source.path);
            if let Some(turn) = std::mem::replace(&mut self.open, resumed) {
                self.parked.insert(previous.path, turn);
            }
        }
    }

    fn open_for(&self, path: &Path) -> Option<&Turn> {
        self.open
            .as_ref()
            .filter(|turn| turn.info.source.as_ref().is_some_and(|s| s.path == path))
    }

    pub(super) fn needs_source_history(&self, path: &Path) -> bool {
        let required = |turn: &Turn| {
            self.provider == ShadowProvider::Codex || turn.first.is_none() || turn.eligible
        };
        self.open_for(path).is_some_and(required)
            || self.parked.get(path).is_some_and(required)
            || (self.current_source.as_ref().is_some_and(|s| s.path == path)
                && self.pending_codex_model.is_some())
    }

    pub(super) fn has_pending_source(&self, path: &Path) -> bool {
        let pending = |turn: &Turn| turn.first.is_some() && turn.eligible;
        self.open_for(path).is_some_and(pending) || self.parked.get(path).is_some_and(pending)
    }

    fn open(
        &mut self,
        value: &Value,
        id: Option<String>,
        offset: u64,
        execution_nonce: Option<String>,
    ) {
        let (model, effort) = self
            .pending_codex_model
            .take()
            .filter(|(candidate, _)| id.as_ref() == Some(candidate))
            .map(|(_, model)| (model.model, model.effort))
            .unwrap_or_default();
        self.starting = timestamp(value).map(|t| t.timestamp_millis());
        self.finished = None;
        self.open = Some(Turn {
            info: TurnInfo {
                cancelled_notice: None,
                source: self.current_source.clone(),
                offset,
                context_window: value
                    .pointer("/payload/model_context_window")
                    .and_then(Value::as_u64)
                    .or(self.context_window),
                model,
                effort,
                started: timestamp(value),
                claude_channel: (self.provider == ShadowProvider::Claude).then_some(self.channel),
                session_id: value["sessionId"]
                    .as_str()
                    .filter(|_| value["type"] != "assistant")
                    .map(str::to_owned),
                used: None,
            },
            id,
            execution_nonce,
            ..Default::default()
        });
    }

    pub(super) fn physical_end(&mut self, path: &Path) {
        if self.open_for(path).is_some() {
            self.open = None;
        }
        self.parked.remove(path);
        if self.current_source.as_ref().is_some_and(|s| s.path == path) {
            self.pending_codex_model = None;
        }
    }

    pub(super) fn prompt(
        &mut self,
        value: &Value,
        offset: u64,
        execution: impl FnOnce() -> Option<String>,
    ) -> Vec<Derived> {
        if self.provider != ShadowProvider::Claude {
            return Vec::new();
        }
        let execution_nonce = execution();
        let mut work = Vec::new();
        if let Some(turn) = &mut self.open
            && let Some(first) = &turn.first
        {
            if turn.execution_nonce.is_none() || execution_nonce.is_none() {
                return work;
            }
            if turn.execution_nonce == execution_nonce {
                turn.through_ms = timestamp(value).map(|t| t.timestamp_millis());
                turn.answer = None;
                return work;
            }
            let mut unit_key = first.clone();
            unit_key.kind = UnitKind::Tool;
            unit_key.native_key.push_str(TURN_SUMMARY_SUFFIX);
            if self.disposed.contains(&unit_key) {
                return work;
            }
            if turn.eligible {
                work.push(Derived::Excluded {
                    unit_key,
                    reason: TURN_SUMMARY_REPLACED.into(),
                });
            }
        }
        self.open(value, None, offset, execution_nonce);
        work
    }

    pub(super) fn start(&mut self, value: &Value, id: Option<String>, offset: u64) {
        if self.provider == ShadowProvider::Codex
            && self.open.as_ref().is_none_or(|turn| turn.id != id)
        {
            self.open(value, id, offset, None);
        }
    }

    pub(super) fn assistant(&mut self, value: &Value, offset: u64) {
        if self.provider != ShadowProvider::Claude
            || crate::services::tui_turn_state::claude_sidechain_record(value)
        {
            return;
        }
        if self.open.is_none() && !claude_resume_chrome_row(value) {
            self.open(value, None, offset, None);
        }
        let Some(turn) = &mut self.open else { return };
        turn.failure = claude_failure(value);
        let info = &mut turn.info;
        let session = value["sessionId"].as_str();
        if value["isMeta"] == true
            || session
                .zip(info.session_id.as_deref())
                .is_some_and(|(row, open)| row != open)
        {
            return;
        }
        if info.session_id.is_none() {
            info.session_id = session.map(str::to_owned);
        }
        let message = &value["message"];
        if turn.failure.is_some() || message["model"] == "<synthetic>" {
            return;
        }
        turn.claude_children.observe_in_turn(value);
        if let Some(name) = message["model"].as_str().and_then(model_name) {
            if info.model.as_deref().is_some_and(|old| old != name) {
                info.effort = None;
            }
            info.model = Some(name.to_owned());
        }
        if let Some(effort) = ["perTurnEffort", "effort"]
            .into_iter()
            .find_map(|field| quota::claude_effort(value[field].as_str()?))
        {
            info.effort = Some(effort.to_owned());
        }
        if let Some(usage) = message.get("usage") {
            info.used = [
                "input_tokens",
                "cache_creation_input_tokens",
                "cache_read_input_tokens",
            ]
            .into_iter()
            .filter_map(|k| usage[k].as_u64().map(u128::from))
            .reduce(std::ops::Add::add);
        }
    }

    pub(super) fn observe(&mut self, value: &Value) {
        if self.provider != ShadowProvider::Codex {
            if value["type"] != "assistant"
                && !crate::services::tui_turn_state::claude_sidechain_record(value)
                && let Some(turn) = &mut self.open
                && turn.info.source == self.current_source
            {
                if value["type"] == "attachment"
                    && value["isMeta"] != true
                    && super::input_facts::native::queued_prompt(value)
                {
                    turn.through_ms = timestamp(value).map(|t| t.timestamp_millis());
                    turn.answer = None;
                }
                turn.claude_children.observe_in_turn(value);
            }
            return;
        }
        let stopped_with_children = self.codex_children.observe(value).is_some();
        if let Some((id, model, effort)) = summary_context::context(value)
            && (model.is_some() || effort.is_some())
        {
            let model = summary_context::CodexModel {
                model: model.map(str::to_owned),
                effort: effort.map(str::to_owned),
            };
            if let Some(turn) = &mut self.open
                && turn.id.as_deref() == Some(id)
                && turn.info.source == self.current_source
            {
                turn.info.model = model.model.or(turn.info.model.take());
                turn.info.effort = model.effort.or(turn.info.effort.take());
            } else {
                self.pending_codex_model = Some((id.to_owned(), model));
            }
        }
        let Some(turn) = &mut self.open else {
            return;
        };
        let payload = &value["payload"];
        if stopped_with_children
            && turn.info.source == self.current_source
            && turn.id.as_deref() == payload["turn_id"].as_str()
        {
            turn.stopped_with_children = true;
        }
        match payload["type"].as_str() {
            Some("error") => turn.failure = Some(FailureEvidence::Diagnostic(FailureCause::Other)),
            Some("token_count" | "user_message") if turn.info.source == self.current_source => {
                if payload["turn_id"]
                    .as_str()
                    .is_some_and(|id| turn.id.as_deref() != Some(id))
                {
                    return;
                }
                if payload["type"] == "user_message" {
                    turn.through_ms = timestamp(value).map(|t| t.timestamp_millis());
                    turn.answer = None;
                    return;
                }
                let info = &payload["info"];
                if let Some(input) = info["last_token_usage"]["input_tokens"].as_u64() {
                    turn.info.used = Some(u128::from(input));
                }
                if let Some(window) = info["model_context_window"]
                    .as_u64()
                    .filter(|window| *window > 0)
                {
                    turn.info.context_window = Some(window);
                }
            }
            _ => {}
        }
    }

    pub(super) fn first(&mut self, key: &UnitKey) -> Vec<Derived> {
        let Some(turn) = &mut self.open else {
            return Vec::new();
        };
        if turn.first.is_some() || !matches!(key.kind, UnitKind::Body | UnitKind::Tool) {
            return Vec::new();
        }
        let mut mark = key.clone();
        mark.kind = UnitKind::Tool;
        mark.native_key.push_str("#turn");
        turn.eligible = !self.disposed.contains(key)
            || self
                .turn_marks
                .binary_search_by(|text| text.as_ref().cmp(&mark.native_key))
                .is_ok();
        turn.first = Some(key.clone());
        if !turn.eligible {
            return Vec::new();
        }
        vec![Derived::Excluded {
            unit_key: mark,
            reason: TURN_SUMMARY_OPEN.into(),
        }]
    }

    pub(super) fn close(
        &mut self,
        value: &Value,
        id: Option<&str>,
        (source, version): (Option<&SourceId>, u32),
        (logical_session, binding_origin): (
            impl Fn() -> Option<String>,
            impl Fn() -> Option<NoticeOrigin>,
        ),
    ) -> Vec<Derived> {
        let mut error = None;
        let Some(turn) = self.open.take_if(|turn| {
            if self.provider != ShadowProvider::Codex {
                return true;
            }
            let started = turn.id.as_deref();
            error = summary_context::terminal_error(value, started, id);
            started
                .zip(id)
                .is_none_or(|(ours, closing)| ours == closing)
                && error.as_ref().is_none_or(|(_, _, own)| {
                    *own && source.is_some() && turn.info.source.as_ref() == source
                })
        }) else {
            return Vec::new();
        };
        let mut work = Vec::new();
        let piece = |unit_key, payload, summary| {
            Derived::Piece(PieceWork {
                tool_card_members: Vec::new(),
                unit_key,
                index: 0,
                payload,
                summary,
                notice_origin: None,
                reply: None,
            })
        };
        if version >= crate::services::tui_o::shadow::CODEX_TERMINAL_ERROR_VERSION
            && let Some(((error, cause, _), id)) = error.as_ref().zip(id)
        {
            let observed = timestamp(value);
            let payload =
                codex_terminal_notice([&error.message, &error.code], *cause, observed, || {
                    let (source, started) = source.zip(turn.info.started)?;
                    let root =
                        codex_footer_root(self.channel, source, started, &binding_origin()?)?;
                    let profile = (self.codex_profile_for_sessions)(&root)?;
                    quota::codex_exhausted_reset(&profile, observed?, self.codex_subscription_check)
                });
            let key = UnitKey {
                channel_id: self.channel,
                provider: self.provider,
                native_key: format!("{id}#terminal_error"),
                kind: UnitKind::Body,
            };
            let summary = match cause {
                FailureCause::Conversation | FailureCause::Safety => Outcome::InputRejected,
                _ => Outcome::Failed,
            };
            work.push(piece(key, payload, Some(summary)));
            if version < CODEX_ERROR_FOOTER_VERSION {
                return work;
            }
        }
        let cancelled = match self.provider {
            ShadowProvider::Claude => value["type"] == "user",
            ShadowProvider::Codex => value["payload"]["type"] == "turn_aborted",
        };
        let key = match turn.first {
            Some(first) => turn.eligible.then_some(first),
            None => id
                .filter(|_| {
                    !work.is_empty()
                        || self.provider == ShadowProvider::Codex
                            && cancelled
                            && version >= CODEX_BODYLESS_ABORT_VERSION
                })
                .map(|id| UnitKey {
                    channel_id: self.channel,
                    provider: self.provider,
                    native_key: id.to_owned(),
                    kind: UnitKind::Tool,
                }),
        };
        let Some(mut key) = key else {
            return work;
        };
        let closing = claude_failure(value).or_else(|| {
            let cause = error.as_ref()?.1;
            (cause == FailureCause::Connection).then_some(FailureEvidence::Recorded(cause))
        });
        let failure = FailureEvidence::terminal(turn.failure, closing);
        let failed =
            error.is_some() || value["is_error"] == true || !value["payload"]["error"].is_null();
        let outcome = if cancelled {
            Outcome::Cancelled
        } else if let Some(failure) = failure {
            failure.into()
        } else if failed {
            Outcome::Failed
        } else {
            Outcome::Completed
        };
        let restored_pairs = turn.info.started.and_then(|started| {
            recovery::for_turn(
                match self.provider {
                    ShadowProvider::Claude => "claude",
                    ShadowProvider::Codex => "codex",
                },
                self.channel,
                started,
                &key.native_key,
            )
        });
        key.kind = UnitKind::Tool;
        key.native_key.push_str(TURN_SUMMARY_SUFFIX);
        let completed = outcome == Outcome::Completed;
        if completed && let Some(start) = turn.info.started {
            self.finished = turn
                .answer
                .map(|a| (start.timestamp_millis(), turn.through_ms, a));
        }
        let quota = if self.provider == ShadowProvider::Codex
            && completed
            && turn.info.source.as_ref() == source
            && let Some((source, started)) = source.zip(turn.info.started)
        {
            binding_origin()
                .and_then(|origin| codex_footer_root(key.channel_id, source, started, &origin))
                .and_then(|root| (self.codex_profile_for_sessions)(&root))
                .as_deref()
                .and_then(|profile| quota::verified_codex_quota(profile, Utc::now()))
        } else {
            None
        };
        let mut info = turn.info;
        if cancelled && self.provider == ShadowProvider::Codex {
            info.cancelled_notice = id.and_then(|id| stop_notice(self.channel, id));
        }
        if cancelled && (turn.claude_children.has_running_subagent() || turn.stopped_with_children)
        {
            let notice = info.cancelled_notice.as_deref();
            info.cancelled_notice = Some(cancelled_with_delegation(notice, false));
        }
        info.session_id = info
            .session_id
            .or_else(|| value["sessionId"].as_str().map(str::to_owned));
        let mut payload = info.render(outcome, timestamp(value), logical_session, quota);
        use FailureCause::{Conversation, Safety};
        use FailureEvidence::{Diagnostic, Excluded, Recorded};
        let summary = (work.is_empty() && (!completed || restored_pairs.is_some())).then_some(
            match failure {
                Some(
                    Excluded | Recorded(Conversation | Safety) | Diagnostic(Conversation | Safety),
                ) if !cancelled => Outcome::InputRejected,
                _ => outcome,
            },
        );
        if let Some(pairs) = restored_pairs {
            payload.push_str(&format!("\n-# {}", recovery::notice(pairs, cancelled)));
        }
        work.push(piece(key, payload, summary));
        work
    }
}

impl TurnInfo {
    pub fn render(
        &self,
        outcome: Outcome,
        ended: Option<DateTime<Utc>>,
        logical_session: impl FnOnce() -> Option<String>,
        codex_quota: Option<quota::Quota>,
    ) -> String {
        let started = self.started;
        let snapshot = self.claude_channel.map(|channel| {
            let needs_quota = outcome == Outcome::Completed || outcome == Outcome::AccountLimited;
            let logical = (needs_quota && self.session_id.is_some())
                .then(logical_session)
                .flatten();
            quota::snapshot(
                "claude",
                channel,
                started.map(quota::Selected::Before),
                self.session_id.as_deref(),
                logical.as_deref(),
                needs_quota,
            )
        });
        let quota = codex_quota.or_else(|| snapshot.as_ref()?.quota);
        let ended = ended.filter(|end| started.is_none_or(|start| start <= *end));
        let elapsed_ms = started
            .zip(ended)
            .and_then(|(start, end)| (end - start).num_milliseconds().try_into().ok());
        let mut model = Model {
            name: self.model.as_deref(),
            effort: self.effort.as_deref(),
            ..Model::default()
        };
        let claude_name;
        if let Some(snapshot) = &snapshot {
            model = snapshot.model_between(started.zip(ended), model);
            claude_name = model.name.map(claude_model_name);
            model.name = claude_name.as_deref();
        }
        let mut payload = Footer {
            cancelled_notice: self.cancelled_notice.as_deref(),
            elapsed_ms,
            started,
            ended,
            model,
            quota,
            ..Default::default()
        }
        .render_with_usage(outcome, self.used.zip(self.context_window));
        if outcome == Outcome::AccountLimited
            && let Some(reset) = quota.and_then(quota::Quota::limit_reset)
        {
            payload.push_str(&reset_notice(reset));
        }
        payload
    }
}

fn timestamp(value: &Value) -> Option<DateTime<Utc>> {
    value.get("timestamp")?.as_str()?.parse().ok()
}

pub(super) fn claude_resume_chrome_row(value: &Value) -> bool {
    value.pointer("/message/model").and_then(Value::as_str) == Some("<synthetic>")
        && value.get("isApiErrorMessage") != Some(&Value::Bool(true))
}
