//! Transcript-only turn summaries; durable opening marks distinguish replay from backfill.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::input_notices::NoticeOrigin;
use super::pieces::{Derived, PieceWork};
use crate::services::codex_tui::rollout_index::summary_context;
use crate::services::tui_o::shadow::capture::same_file;
use crate::services::tui_o::shadow::{
    ShadowProvider, SourceId, TURN_SUMMARY_SUFFIX, UnitKey, UnitKeyRef, UnitKind,
};
use crate::services::tui_prompt_dedupe::{
    binding_context::verified_codex_execution_root, binding_events as p5,
};
use crate::services::turn_summary_line::{
    Footer, Model, Outcome, codex_terminal_notice, quota, render,
};

pub const TURN_SUMMARY_OPEN: &str = "turn_summary_open";

#[derive(Default)]
pub struct SummaryInputs {
    pub turn_marks: BTreeSet<String>,
    pub disposed: BTreeSet<u64>,
    pub context_window: Option<u64>,
}

pub(super) struct TurnSummaryRun {
    inputs: SummaryInputs,
    pub(super) codex_profile_for_sessions: fn(&Path) -> Option<String>,
    pub(super) codex_subscription_check: fn(&str) -> bool,
    channel: u64,
    provider: ShadowProvider,
    current: TurnState,
    parked: HashMap<SourceId, TurnState>,
    current_source: Option<SourceId>,
}

#[derive(Default)]
struct TurnState {
    open: Option<Turn>,
    pending_model: Option<(String, summary_context::CodexModel)>,
}

struct Turn {
    codex_source: Option<SourceId>,
    id: Option<String>,
    session_id: Option<String>,
    started: Option<DateTime<Utc>>,
    first: Option<UnitKey>,
    eligible: bool,
    used: Option<u128>,
    context_window: Option<u64>,
    codex_model: Option<summary_context::CodexModel>,
    failed: bool,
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
    let mut exact = false;
    for event in p5::records_strict(channel).ok()?.ok()? {
        let (bound, seq) = match &event.new {
            p5::BindingTarget::Source(bound) if same_file(bound, source) => {
                (Some(bound), event.seq)
            }
            p5::BindingTarget::Resolved {
                source: bound,
                pending_seq,
            } if same_file(bound, source) => (Some(bound), *pending_seq),
            p5::BindingTarget::Pending {
                payload_session_id, ..
            } if payload_session_id == &source.session_id => (None, event.seq),
            _ => continue,
        };
        if event.channel_id != channel
            || event.provider != "codex"
            || event.tmux_session != origin.logical_session
            || event.execution_nonce.as_deref() != Some(origin.execution_nonce.as_str())
        {
            return None;
        }
        exact |=
            bound == Some(source) && (event.seq == origin.binding_seq || seq == origin.binding_seq);
    }
    if !exact {
        return None;
    }
    verified_codex_execution_root(
        channel,
        &source.path,
        (&origin.logical_session, &origin.execution_nonce),
        started,
    )
}

impl TurnSummaryRun {
    pub(super) fn new(channel: u64, provider: ShadowProvider, inputs: SummaryInputs) -> Self {
        Self {
            inputs,
            codex_profile_for_sessions: |_| None,
            codex_subscription_check: |_| false,
            channel,
            provider,
            current: TurnState::default(),
            parked: HashMap::new(),
            current_source: None,
        }
    }

    pub(super) fn enter(&mut self, source: &SourceId) {
        if self.current_source.as_ref() == Some(source) {
            return;
        }
        let next = self.parked.remove(source).unwrap_or_default();
        let previous = std::mem::replace(&mut self.current, next);
        if let Some(id) = self.current_source.replace(source.clone())
            && (previous.open.is_some() || previous.pending_model.is_some())
        {
            self.parked.insert(id, previous);
        }
    }

    fn state(&self, source: &SourceId) -> Option<&TurnState> {
        if self.current_source.as_ref() == Some(source) {
            Some(&self.current)
        } else {
            self.parked.get(source)
        }
    }

    pub(super) fn restore(&mut self, source: &SourceId, mut seed: Self) {
        if let Some(turn) = seed.current.open.as_mut()
            && let Some(first) = turn.first.as_ref()
        {
            turn.eligible = Self::eligible(&self.inputs, first);
        }
        if self.current_source.as_ref() == Some(source) {
            self.current = seed.current;
        } else if seed.current.open.is_some() || seed.current.pending_model.is_some() {
            self.parked.insert(source.clone(), seed.current);
        } else {
            self.parked.remove(source);
        }
    }

    pub(super) fn has_pending_projection_probe(&self) -> bool {
        self.current
            .open
            .as_ref()
            .is_some_and(|turn| turn.first.is_some() && turn.eligible)
    }

    pub(super) fn needs_source_history(&self, source: &SourceId) -> bool {
        let required = |turn: &Turn| {
            self.provider == ShadowProvider::Codex || turn.first.is_none() || turn.eligible
        };
        self.state(source).is_some_and(|state| {
            state.open.as_ref().is_some_and(required) || state.pending_model.is_some()
        })
    }

    pub(super) fn has_pending_source(&self, path: &Path) -> bool {
        let pending = |turn: &Turn| turn.first.is_some() && turn.eligible;
        (self
            .current_source
            .as_ref()
            .is_some_and(|source| source.path == path)
            && self.current.open.as_ref().is_some_and(pending))
            || self.parked.iter().any(|(source, state)| {
                source.path == path && state.open.as_ref().is_some_and(pending)
            })
    }

    fn open(&mut self, value: &Value, id: Option<String>, codex_source: Option<&SourceId>) {
        let codex_model = self
            .current
            .pending_model
            .take()
            .filter(|(candidate, _)| id.as_ref() == Some(candidate))
            .map(|(_, model)| model);
        self.current.open = Some(Turn {
            codex_source: codex_source.cloned(),
            id,
            session_id: value
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_owned),
            started: timestamp(value),
            first: None,
            eligible: false,
            used: None,
            context_window: value
                .pointer("/payload/model_context_window")
                .and_then(Value::as_u64),
            codex_model,
            failed: false,
        });
    }

    pub(super) fn physical_end(&mut self, source: &SourceId) {
        if self.current_source.as_ref() == Some(source) {
            self.current.open = None;
            self.current.pending_model = None;
        }
        self.parked.remove(source);
    }

    pub(super) fn prompt(&mut self, value: &Value) {
        if self.provider == ShadowProvider::Claude
            && self
                .current
                .open
                .as_ref()
                .is_none_or(|turn| turn.first.is_none())
        {
            self.open(value, None, None);
        }
    }

    pub(super) fn start(&mut self, value: &Value, id: Option<String>, source: Option<&SourceId>) {
        if self.provider == ShadowProvider::Codex
            && (self.current.open.is_none()
                || self.current.open.as_ref().is_some_and(|turn| turn.id != id))
        {
            self.open(value, id, source);
        }
    }

    pub(super) fn assistant(&mut self, value: &Value) {
        if self.provider != ShadowProvider::Claude {
            return;
        }
        if self.current.open.is_none() {
            if claude_resume_chrome_row(value) {
                return;
            }
            self.open(value, None, None);
        }
        let Some(turn) = self.current.open.as_mut() else {
            return;
        };
        if let Some(session) = value.get("sessionId").and_then(Value::as_str) {
            turn.session_id = Some(session.to_owned());
        }
        turn.failed = value.get("isApiErrorMessage") == Some(&Value::Bool(true));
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
            if let Some(turn) = &mut self.current.open
                && turn.id.as_deref() == Some(id)
            {
                if let Some(existing) = &mut turn.codex_model {
                    existing.model = model.model.or(existing.model.take());
                    existing.effort = model.effort.or(existing.effort.take());
                } else {
                    turn.codex_model = Some(model);
                }
            } else {
                self.current.pending_model = Some((id.to_owned(), model));
            }
        }
        let Some(turn) = &mut self.current.open else {
            return;
        };
        match value.pointer("/payload/type").and_then(Value::as_str) {
            Some("error") => turn.failed = true,
            Some("token_count") => {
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

    fn eligible(inputs: &SummaryInputs, key: &UnitKey) -> bool {
        !inputs.disposed.contains(&UnitKeyRef::from(key).unit_hash())
            || inputs
                .turn_marks
                .contains(&format!("{}#turn", key.native_key))
    }

    pub(super) fn seed_first(&mut self, key: &UnitKey) -> bool {
        if !matches!(key.kind, UnitKind::Body | UnitKind::Tool) {
            return false;
        }
        let Some(turn) = &mut self.current.open else {
            return false;
        };
        if turn.first.is_some() {
            return false;
        }
        turn.eligible = Self::eligible(&self.inputs, key);
        turn.first = Some(key.clone());
        turn.eligible
    }

    pub(super) fn first(&mut self, key: &UnitKey) -> Vec<Derived> {
        if !self.seed_first(key) {
            return Vec::new();
        }
        let mut mark = key.clone();
        mark.kind = UnitKind::Tool;
        mark.native_key.push_str("#turn");
        vec![Derived::Excluded {
            unit_key: mark,
            reason: TURN_SUMMARY_OPEN.into(),
        }]
    }

    pub(super) fn lacks_turn_for_error(&self, source: &SourceId, value: &Value) -> bool {
        if value["type"] != "event_msg" || value["payload"]["type"] != "task_complete" {
            return false;
        }
        let Some(id) = crate::services::agent_protocol::codex_payload_turn_id(&value["payload"])
        else {
            return false;
        };
        if summary_context::terminal_error(value, None, Some(id)).is_none() {
            return false;
        }
        let open = self.state(source).and_then(|state| state.open.as_ref());
        !open.is_some_and(|turn| {
            turn.id.as_deref() == Some(id) && turn.codex_source.as_ref() == Some(source)
        })
    }

    fn take_closed(
        &mut self,
        value: &Value,
        id: Option<&str>,
        source: Option<&SourceId>,
    ) -> Option<(
        Turn,
        Option<(crate::services::agent_protocol::CodexTurnError, bool)>,
    )> {
        let error = (self.provider == ShadowProvider::Codex)
            .then(|| {
                let started = self
                    .current
                    .open
                    .as_ref()
                    .and_then(|turn| turn.id.as_deref());
                summary_context::terminal_error(value, started, id)
            })
            .flatten();
        if self.provider == ShadowProvider::Codex
            && self.current.open.as_ref().is_some_and(|turn| {
                turn.id
                    .as_deref()
                    .zip(id)
                    .is_some_and(|(ours, closing)| ours != closing)
                    || error.as_ref().is_some_and(|(_, own)| {
                        !own || source.is_none() || turn.codex_source.as_ref() != source
                    })
            })
        {
            return None;
        }
        self.current.open.take().map(|turn| (turn, error))
    }

    pub(super) fn seed_close(
        &mut self,
        value: &Value,
        id: Option<&str>,
        source: Option<&SourceId>,
    ) {
        let _ = self.take_closed(value, id, source);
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
        let Some((turn, error)) = self.take_closed(value, id, source) else {
            return Vec::new();
        };
        if version >= crate::services::tui_o::shadow::CODEX_TERMINAL_ERROR_VERSION
            && let Some(((error, _), id)) = error.as_ref().zip(id)
        {
            let observed = timestamp(value);
            let payload = codex_terminal_notice(&error.message, &error.code, observed, || {
                let (source, started) = source.zip(turn.started)?;
                let root = codex_footer_root(self.channel, source, started, &binding_origin()?)?;
                let profile = (self.codex_profile_for_sessions)(&root)?;
                quota::codex_exhausted_reset(&profile, observed?, self.codex_subscription_check)
            });
            return vec![Derived::Piece(PieceWork {
                tool_card_members: Vec::new(),
                unit_key: UnitKey {
                    channel_id: self.channel,
                    provider: self.provider,
                    native_key: format!("{id}#terminal_error"),
                    kind: UnitKind::Body,
                },
                index: 0,
                payload,
                output_origin: None,
                notice_origin: None,
                reply: None,
            })];
        }
        let Some(mut key) = turn.first.filter(|_| turn.eligible) else {
            return Vec::new();
        };
        let cancelled = match self.provider {
            ShadowProvider::Claude => value.get("type").and_then(Value::as_str) == Some("user"),
            ShadowProvider::Codex => {
                value.pointer("/payload/type").and_then(Value::as_str) == Some("turn_aborted")
            }
            ShadowProvider::Antigravity => return Vec::new(),
        };
        let failed = turn.failed
            || error.is_some()
            || value.get("is_error") == Some(&Value::Bool(true))
            || value
                .pointer("/payload/error")
                .is_some_and(|error| !error.is_null());
        let outcome = if cancelled {
            Outcome::Cancelled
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
                    .or(self.inputs.context_window)
                    .filter(|window| *window > 0),
            )
            .map(|(used, window)| {
                ((used.min(u128::from(window)) * 100) / u128::from(window)) as u8
            });
        key.kind = UnitKind::Tool;
        key.native_key.push_str(TURN_SUMMARY_SUFFIX);
        let completed = outcome == Outcome::Completed;
        let snapshot = (self.provider == ShadowProvider::Claude).then(|| {
            let session_id = turn
                .session_id
                .as_deref()
                .or_else(|| value.get("sessionId").and_then(Value::as_str));
            let logical_session = (completed && session_id.is_some())
                .then(logical_session)
                .flatten();
            quota::snapshot(
                "claude",
                key.channel_id,
                turn.started.map(quota::Selected::Before),
                session_id,
                logical_session.as_deref(),
                completed,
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
                .and_then(quota::verified_codex_quota)
        } else {
            snapshot.as_ref().and_then(|snapshot| snapshot.quota)
        };
        let model = if let Some(codex) = &turn.codex_model {
            Model {
                name: codex.model.as_deref(),
                effort: codex.effort.as_deref(),
                fast: false,
            }
        } else {
            snapshot.as_ref().map_or_else(Model::default, |snapshot| {
                snapshot.model_between(turn.started.zip(ended))
            })
        };
        vec![Derived::Piece(PieceWork {
            tool_card_members: Vec::new(),
            output_origin: None,
            unit_key: key,
            index: 0,
            payload: render(
                outcome,
                Footer {
                    elapsed_ms: elapsed,
                    started: turn.started,
                    ended,
                    model,
                    context_pct: percent,
                    quota,
                },
            ),
            notice_origin: None,
            reply: None,
        })]
    }
}

fn timestamp(value: &Value) -> Option<DateTime<Utc>> {
    value.get("timestamp")?.as_str()?.parse().ok()
}

pub(super) fn claude_resume_chrome_row(value: &Value) -> bool {
    value.pointer("/message/model").and_then(Value::as_str) == Some("<synthetic>")
        && value.get("isApiErrorMessage") != Some(&Value::Bool(true))
}
