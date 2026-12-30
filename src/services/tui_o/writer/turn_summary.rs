use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::input_notices::NoticeOrigin;
use super::pieces::{Derived, Disposed, PieceWork};
use crate::domain::provider_error::{FailureCause, FailureEvidence, claude_failure};
use crate::services::codex_tui::rollout_index::summary_context;
use crate::services::tui_o::shadow::capture::same_file;
use crate::services::tui_o::shadow::{
    CODEX_BODYLESS_ABORT_VERSION, CODEX_ERROR_FOOTER_VERSION, ShadowProvider, SourceId,
    TURN_SUMMARY_SUFFIX, UnitKey, UnitKind,
};
use crate::services::tui_o::store::ledger::exclusion_reason::TURN_SUMMARY_REPLACED;
use crate::services::tui_prompt_dedupe::{
    binding_context::verified_codex_execution_root, binding_events as p5,
};
use crate::services::turn_summary_line::{
    Footer, Model, Outcome, claude_model_name, codex_terminal_notice, model_name, quota, recovery,
    render, reset_notice,
};

use super::translate::Thoughts;

pub const TURN_SUMMARY_OPEN: &str = "turn_summary_open";

pub struct SummaryInputs {
    pub turn_marks: BTreeSet<String>,
    pub disposed: BTreeSet<u64>,
    pub context_window: Option<u64>,
}

pub(super) struct TurnSummaryRun {
    turn_marks: Box<[Box<str>]>,
    disposed: Disposed,
    context_window: Option<u64>,
    pub(super) codex_profile_for_sessions: fn(&Path) -> Option<String>,
    pub(super) codex_subscription_check: fn(&str) -> bool,
    channel: u64,
    provider: ShadowProvider,
    open: Option<Turn>,
    parked: HashMap<PathBuf, Turn>,
    current_source: Option<PathBuf>,
    pending_codex_model: Option<(String, summary_context::CodexModel)>,
}

struct Turn {
    thoughts: Thoughts,
    source: Option<PathBuf>,
    codex_source: Option<SourceId>,
    id: Option<String>,
    session_id: Option<String>,
    execution_nonce: Option<String>,
    started: Option<DateTime<Utc>>,
    first: Option<UnitKey>,
    eligible: bool,
    used: Option<u128>,
    context_window: Option<u64>,
    model: Option<String>,
    effort: Option<String>,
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
    pub(super) fn current_thoughts(&mut self) -> Option<&mut Thoughts> {
        self.open
            .as_mut()
            .filter(|t| t.eligible && t.source == self.current_source)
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
            pending_codex_model: None,
        }
    }

    pub(super) fn enter(&mut self, path: &Path) {
        if self.current_source.as_deref() == Some(path) {
            return;
        }
        self.pending_codex_model = None;
        let previous = self.current_source.replace(path.to_owned());
        if self.provider == ShadowProvider::Claude
            && let Some(previous) = previous
        {
            let resumed = self.parked.remove(path);
            if let Some(turn) = std::mem::replace(&mut self.open, resumed) {
                self.parked.insert(previous, turn);
            }
        }
    }

    fn open_for(&self, path: &Path) -> Option<&Turn> {
        self.open
            .as_ref()
            .filter(|turn| turn.source.as_deref() == Some(path))
    }

    pub(super) fn needs_source_history(&self, path: &Path) -> bool {
        let required = |turn: &Turn| {
            self.provider == ShadowProvider::Codex || turn.first.is_none() || turn.eligible
        };
        self.open_for(path).is_some_and(required)
            || self.parked.get(path).is_some_and(required)
            || (self.current_source.as_deref() == Some(path) && self.pending_codex_model.is_some())
    }

    pub(super) fn has_pending_source(&self, path: &Path) -> bool {
        let pending = |turn: &Turn| turn.first.is_some() && turn.eligible;
        self.open_for(path).is_some_and(pending) || self.parked.get(path).is_some_and(pending)
    }

    fn open(
        &mut self,
        value: &Value,
        id: Option<String>,
        codex_source: Option<&SourceId>,
        execution_nonce: Option<String>,
    ) {
        let (model, effort) = self
            .pending_codex_model
            .take()
            .filter(|(candidate, _)| id.as_ref() == Some(candidate))
            .map(|(_, model)| (model.model, model.effort))
            .unwrap_or_default();
        self.open = Some(Turn {
            thoughts: Default::default(),
            source: self.current_source.clone(),
            codex_source: codex_source.cloned(),
            id,
            session_id: value["sessionId"]
                .as_str()
                .filter(|_| value["type"] != "assistant")
                .map(str::to_owned),
            execution_nonce,
            started: timestamp(value),
            first: None,
            eligible: false,
            used: None,
            context_window: value
                .pointer("/payload/model_context_window")
                .and_then(Value::as_u64),
            model,
            effort,
            failure: None,
        });
    }

    pub(super) fn physical_end(&mut self, path: &Path) {
        if self.open_for(path).is_some() {
            self.open = None;
        }
        self.parked.remove(path);
        if self.current_source.as_deref() == Some(path) {
            self.pending_codex_model = None;
        }
    }

    pub(super) fn prompt(
        &mut self,
        value: &Value,
        execution: impl FnOnce() -> Option<String>,
    ) -> Vec<Derived> {
        if self.provider != ShadowProvider::Claude
            || self
                .open
                .as_ref()
                .is_some_and(|turn| turn.first.is_some() && turn.execution_nonce.is_none())
        {
            return Vec::new();
        }
        let execution_nonce = execution();
        let mut work = Vec::new();
        if let Some(turn) = &self.open
            && let Some(first) = &turn.first
        {
            if turn
                .execution_nonce
                .as_ref()
                .zip(execution_nonce.as_ref())
                .is_none_or(|(before, now)| before == now)
            {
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
        self.open(value, None, None, execution_nonce);
        work
    }

    pub(super) fn start(&mut self, value: &Value, id: Option<String>, source: Option<&SourceId>) {
        if self.provider == ShadowProvider::Codex
            && self.open.as_ref().is_none_or(|turn| turn.id != id)
        {
            self.open(value, id, source, None);
        }
    }

    pub(super) fn assistant(&mut self, value: &Value) {
        if self.provider != ShadowProvider::Claude {
            return;
        }
        if self.open.is_none() {
            if claude_resume_chrome_row(value) {
                return;
            }
            self.open(value, None, None, None);
        }
        let Some(turn) = self.open.as_mut() else {
            return;
        };
        if value["isSidechain"] != true {
            turn.failure = claude_failure(value);
            let session = value["sessionId"].as_str();
            if value["isMeta"] != true
                && session
                    .zip(turn.session_id.as_deref())
                    .is_none_or(|(row, open)| row == open)
            {
                if turn.session_id.is_none() {
                    turn.session_id = session.map(str::to_owned);
                }
                if turn.failure.is_none() && value["message"]["model"] != "<synthetic>" {
                    if let Some(name) = value["message"]["model"].as_str().and_then(model_name)
                        && turn.model.as_deref() != Some(name)
                    {
                        if turn.model.is_some() {
                            turn.effort = None;
                        }
                        turn.model = Some(name.to_owned());
                    }
                    if let Some(effort) = ["perTurnEffort", "effort"]
                        .into_iter()
                        .find_map(|field| quota::claude_effort(value[field].as_str()?))
                    {
                        turn.effort = Some(effort.to_owned());
                    }
                }
            }
        }
        if let Some(usage) = value
            .pointer("/message/usage")
            .filter(|usage| usage.is_object())
        {
            turn.used = Some(
                [
                    "input_tokens",
                    "cache_creation_input_tokens",
                    "cache_read_input_tokens",
                ]
                .iter()
                .map(|field| u128::from(usage.get(*field).and_then(Value::as_u64).unwrap_or(0)))
                .sum(),
            );
        }
    }

    pub(super) fn observe(&mut self, value: &Value) {
        if self.provider != ShadowProvider::Codex {
            return;
        }
        if let Some((id, model, effort)) = summary_context::context(value)
            && (model.is_some() || effort.is_some())
        {
            let model = summary_context::CodexModel {
                model: model.map(str::to_owned),
                effort: effort.map(str::to_owned),
            };
            if let Some(turn) = &mut self.open
                && turn.id.as_deref() == Some(id)
                && turn.source == self.current_source
            {
                turn.model = model.model.or(turn.model.take());
                turn.effort = model.effort.or(turn.effort.take());
            } else {
                self.pending_codex_model = Some((id.to_owned(), model));
            }
        }
        let Some(turn) = &mut self.open else {
            return;
        };
        match value.pointer("/payload/type").and_then(Value::as_str) {
            Some("error") => turn.failure = Some(FailureEvidence::Diagnostic(FailureCause::Other)),
            Some("token_count") if turn.source == self.current_source => {
                let payload = &value["payload"];
                if payload["turn_id"]
                    .as_str()
                    .is_some_and(|id| turn.id.as_deref() != Some(id))
                {
                    return;
                }
                let info = &payload["info"];
                if let Some(input) = info["last_token_usage"]["input_tokens"].as_u64() {
                    turn.used = Some(u128::from(input));
                }
                if let Some(window) = info["model_context_window"]
                    .as_u64()
                    .filter(|window| *window > 0)
                {
                    turn.context_window = Some(window);
                }
            }
            _ => {}
        }
    }

    pub(super) fn first(&mut self, key: &UnitKey) -> Vec<Derived> {
        if !matches!(key.kind, UnitKind::Body | UnitKind::Tool) {
            return Vec::new();
        }
        let Some(turn) = &mut self.open else {
            return Vec::new();
        };
        if turn.first.is_some() {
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
        let error = (self.provider == ShadowProvider::Codex)
            .then(|| {
                let started = self.open.as_ref().and_then(|turn| turn.id.as_deref());
                summary_context::terminal_error(value, started, id)
            })
            .flatten();
        if self.provider == ShadowProvider::Codex
            && self.open.as_ref().is_some_and(|turn| {
                turn.id
                    .as_deref()
                    .zip(id)
                    .is_some_and(|(ours, closing)| ours != closing)
                    || error.as_ref().is_some_and(|(_, _, own)| {
                        !own || source.is_none() || turn.codex_source.as_ref() != source
                    })
            })
        {
            return Vec::new();
        }
        let Some(turn) = self.open.take() else {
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
                    let (source, started) = source.zip(turn.started)?;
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
            ShadowProvider::Claude => value.get("type").and_then(Value::as_str) == Some("user"),
            ShadowProvider::Codex => {
                value.pointer("/payload/type").and_then(Value::as_str) == Some("turn_aborted")
            }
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
        let failed = error.is_some()
            || value.get("is_error") == Some(&Value::Bool(true))
            || value
                .pointer("/payload/error")
                .is_some_and(|error| !error.is_null());
        let outcome = if cancelled {
            Outcome::Cancelled
        } else if let Some(failure) = failure {
            failure.into()
        } else if failed {
            Outcome::Failed
        } else {
            Outcome::Completed
        };
        let ended = timestamp(value).filter(|end| turn.started.is_none_or(|start| start <= *end));
        let elapsed = turn.started.zip(ended).and_then(|(start, end)| {
            u64::try_from(end.signed_duration_since(start).num_milliseconds()).ok()
        });
        let percent = turn
            .used
            .zip(
                turn.context_window
                    .or(self.context_window)
                    .filter(|window| *window > 0),
            )
            .map(|(used, window)| {
                ((used.min(u128::from(window)) * 100) / u128::from(window)) as u8
            });
        let restored_pairs = turn.started.and_then(|started| {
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
        let snapshot = (self.provider == ShadowProvider::Claude).then(|| {
            let session_id = turn
                .session_id
                .as_deref()
                .or_else(|| value.get("sessionId").and_then(Value::as_str));
            let needs_quota = completed || outcome == Outcome::AccountLimited;
            let logical_session = (needs_quota && session_id.is_some())
                .then(logical_session)
                .flatten();
            quota::snapshot(
                "claude",
                key.channel_id,
                turn.started.map(quota::Selected::Before),
                session_id,
                logical_session.as_deref(),
                needs_quota,
            )
        });
        let quota = if self.provider == ShadowProvider::Codex
            && completed
            && turn.codex_source.as_ref() == source
            && let Some((source, started)) = source.zip(turn.started)
        {
            binding_origin()
                .and_then(|origin| codex_footer_root(key.channel_id, source, started, &origin))
                .and_then(|root| (self.codex_profile_for_sessions)(&root))
                .as_deref()
                .and_then(|profile| quota::verified_codex_quota(profile, Utc::now()))
        } else {
            snapshot.as_ref().and_then(|snapshot| snapshot.quota)
        };
        let model = Model {
            name: turn.model.as_deref(),
            effort: turn.effort.as_deref(),
            ..Model::default()
        };
        let model = match &snapshot {
            Some(snapshot) => snapshot.model_between(turn.started.zip(ended), model),
            None => model,
        };
        let claude_name = snapshot.as_ref().and(model.name).map(claude_model_name);
        let model = Model {
            name: claude_name.as_deref().or(model.name),
            ..model
        };
        let mut payload = render(
            outcome,
            Footer {
                elapsed_ms: elapsed,
                started: turn.started,
                ended,
                model,
                context_pct: percent,
                quota,
            },
        );
        if outcome == Outcome::AccountLimited
            && let Some(reset) = quota.and_then(quota::Quota::limit_reset)
        {
            payload.push_str(&reset_notice(reset));
        }
        let summary =
            (work.is_empty() && (!completed || restored_pairs.is_some())).then_some(
                match failure {
                    Some(
                        FailureEvidence::Excluded
                        | FailureEvidence::Recorded(
                            FailureCause::Conversation | FailureCause::Safety,
                        )
                        | FailureEvidence::Diagnostic(
                            FailureCause::Conversation | FailureCause::Safety,
                        ),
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

fn timestamp(value: &Value) -> Option<DateTime<Utc>> {
    value.get("timestamp")?.as_str()?.parse().ok()
}

pub(super) fn claude_resume_chrome_row(value: &Value) -> bool {
    value.pointer("/message/model").and_then(Value::as_str) == Some("<synthetic>")
        && value.get("isApiErrorMessage") != Some(&Value::Bool(true))
}
