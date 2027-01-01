use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::Value;
use tokio::time::Instant;

use super::pieces::{Derived, PieceWork, TOOL_CALL_CARD, TOOL_CALL_PANEL};
use crate::domain::tool_summary::code_mode::is_script_command;
use crate::domain::tool_summary::{
    class as tool_class, description_text, safe_tool_summary, tool_card_extras,
};
use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKind};
pub(super) use crate::services::tui_o::store::ledger::tool_cards::ToolMeta;
use crate::services::tui_o::store::ledger::{
    CardKey, CardMap, CardSnapshot, LedgerState, Prefix, ResultKey,
    exclusion_reason::TOOL_CALL_REPL,
    prefix,
    tool_cards::{CardEntry, CardState, ReplChange, ReplError, Row, card_key},
};
use crate::services::tui_o::store::tool_card_switch::Level;

pub(super) mod edits;
use edits::Edits;

const WINDOW: Duration = Duration::from_secs(2);
const MAX_CALLS: usize = 8;
const MAX_ROWS: usize = 14;
const MAX_UNITS: usize = 1800;

fn window_expired(first: Option<DateTime<Utc>>, now: Option<DateTime<Utc>>) -> bool {
    first
        .zip(now)
        .is_some_and(|(first, now)| (now - first).to_std().is_ok_and(|age| age >= WINDOW))
}

fn exceeds_limit<'a>(rows: impl Iterator<Item = Line<'a>>) -> bool {
    units(&render(rows, Layout::Boundary)) > MAX_UNITS
}

pub struct ToolCardInputs {
    pub known: BTreeSet<UnitKey>,
    pub recorded_cards: BTreeSet<UnitKey>,
    pub switch: Arc<dyn Fn() -> Level + Send + Sync>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Membership {
    Ungrouped,
    Unpublished,
    Closed,
}

pub(super) struct ToolCardRun {
    known: BTreeMap<Prefix, BTreeSet<CardKey>>,
    recorded_cards: BTreeSet<UnitKey>,
    switch: Arc<dyn Fn() -> Level + Send + Sync>,
    rows: Vec<Row>,
    pub(super) cwd: Option<String>,
    clock: (Instant, DateTime<Utc>),
    observed_at: Option<DateTime<Utc>>,
    first_at: Option<DateTime<Utc>>,
    deadline: Option<Instant>,
    pub(super) calls: Arc<CardSnapshot>,
    overrides: CardMap<Membership>,
    unpublished: HashMap<UnitKey, (String, Vec<String>)>,
    repl_calls: ReplCalls,
    scripts: Scripts,
    pub(super) entries: Vec<CardEntry>,
    pub(super) edits: Edits,
}

impl ToolCardRun {
    pub(super) fn new(inputs: ToolCardInputs) -> Self {
        let mut known = BTreeMap::<_, Vec<_>>::new();
        for key in inputs.known {
            known
                .entry(prefix(&key))
                .or_default()
                .push(ResultKey::parse(&key.native_key).owned());
        }
        Self {
            known: known
                .into_iter()
                .map(|(scope, keys)| (scope, keys.into_iter().collect()))
                .collect(),
            recorded_cards: inputs.recorded_cards,
            switch: inputs.switch,
            rows: Vec::new(),
            cwd: None,
            clock: (Instant::now(), Utc::now()),
            observed_at: None,
            first_at: None,
            deadline: None,
            calls: Arc::default(),
            overrides: CardMap::new(),
            unpublished: HashMap::new(),
            repl_calls: ReplCalls::default(),
            scripts: Scripts::default(),
            entries: Vec::new(),
            edits: Edits::default(),
        }
    }

    pub(super) fn projection_debt(&self) -> usize {
        usize::from(!self.rows.is_empty()) + self.entries.len() + self.edits.dirty()
    }

    fn record_member(&mut self, scope: Prefix, member: &Arc<CardKey>, status: Option<Membership>) {
        if !self.recorded_cards.is_empty() {
            self.recorded_cards.remove(&member.unit(scope));
        }
        if let Some(known) = self.known.get_mut(&scope) {
            known.remove(member.as_ref());
        }
        if let Some(status) = status {
            self.overrides
                .entry(scope)
                .or_default()
                .insert(member.clone(), status);
        } else if let Some(overrides) = self.overrides.get_mut(&scope) {
            overrides.remove(member);
        }
    }

    pub(super) fn restore(&mut self, ledger: &LedgerState) {
        self.calls = ledger.card_snapshot();
        let mut grouped = CardMap::new();
        for (scope, count) in ledger.card_call_counts() {
            grouped.entry(scope).or_default().reserve(count);
        }
        for (ref key, card) in ledger.tool_cards() {
            let posted = ledger.tool_card_message(key).is_some();
            let unpublished = !posted && ledger.excluded(key).is_none();
            for (scope, member) in card.members(prefix(key)) {
                grouped.entry(scope).or_default().insert(member.clone(), ());
                let status = if unpublished {
                    Some(Membership::Unpublished)
                } else {
                    (scope.2 != UnitKind::Tool).then_some(Membership::Closed)
                };
                self.record_member(scope, member, status);
            }
            let state = card.state.as_deref();
            if unpublished {
                let content = ledger.latest_piece(key, 0).map_or_else(
                    || state.map_or_else(String::new, |card| payload(&card.original, false)),
                    |(_, piece)| piece.payload.clone(),
                );
                let members = card
                    .members(prefix(key))
                    .map(|(_, member)| member.native_key());
                self.unpublished
                    .insert(key.clone(), (content, members.collect()));
            }
            if let Some(state) = state {
                self.edits.track(key.clone(), &state.original, Some(state));
            }
        }
        for (&scope, calls) in self.calls.iter() {
            let members = &grouped[&scope];
            for (member, excluded) in calls.iter() {
                if !members.contains_key(member) {
                    self.overrides
                        .entry(scope)
                        .or_default()
                        .insert(member.clone(), Membership::Ungrouped);
                    if excluded && member.is_tool_name() {
                        self.recorded_cards.insert(member.unit(scope));
                    }
                }
            }
        }
    }

    fn membership(&self, key: &UnitKey) -> Membership {
        let scope = prefix(key);
        let native = ResultKey::parse(&key.native_key);
        if let Some(value) = self
            .overrides
            .get(&scope)
            .and_then(|calls| calls.get(&native))
        {
            *value
        } else if self
            .calls
            .get(&scope)
            .is_some_and(|calls| calls.contains(native))
        {
            Membership::Closed
        } else {
            Membership::Ungrouped
        }
    }

    pub(super) fn post_deadline(&self) -> Option<Instant> {
        self.deadline
    }

    pub(super) fn expire(&mut self, now: Instant) -> Vec<Derived> {
        if self.deadline.is_some_and(|deadline| deadline <= now) {
            self.close()
        } else {
            Vec::new()
        }
    }

    pub(super) fn observe(&mut self, value: &Value) -> Vec<Derived> {
        self.repl_calls.observe(value);
        let cwd = value
            .get("cwd")
            .or_else(|| value.get("payload")?.get("cwd"));
        if let Some(cwd) = cwd.and_then(Value::as_str) {
            self.cwd = Some(cwd.into());
        }
        self.observed_at = value
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|stamp| DateTime::parse_from_rfc3339(stamp).ok())
            .map(|at| at.to_utc());
        if self.scripts.start_turn(value) {
            self.edits.forget_settled();
        }
        if let Some((id, code)) = self.scripts.observe(value, self.observed_at) {
            if let Some(row) = self.rows.iter_mut().find(|row| row.meta.id == id) {
                row.status = '✗';
                row.meta.exit_code = Some(code);
            }
            self.edits.fail_settled(&id, code);
        }
        self.settle_repls(value);
        if window_expired(self.first_at, self.observed_at) {
            self.close()
        } else {
            Vec::new()
        }
    }

    pub(super) fn tools(&self, provider: ShadowProvider, value: &Value) -> Vec<ToolMeta> {
        let blocks: Vec<&Value> = match provider {
            ShadowProvider::Claude => value
                .pointer("/message/content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|block| block["type"] == "tool_use")
                .collect(),
            ShadowProvider::Codex => value.get("payload").into_iter().collect(),
        };
        blocks
            .into_iter()
            .map(|block| {
                let name = block["name"].as_str().unwrap_or("");
                let claude = provider == ShadowProvider::Claude;
                let repl = claude && name == "REPL";
                let description = block.pointer("/input/description").and_then(Value::as_str);
                let repl_summary = description
                    .filter(|_| repl)
                    .and_then(|text| description_text(text, true));
                let input = ["arguments", "input", "action"]
                    .iter()
                    .find_map(|field| block.get(*field));
                let input = match input {
                    Some(Value::String(text)) => text.clone(),
                    Some(value) => value.to_string(),
                    None => String::new(),
                };
                let id = block
                    .get("call_id")
                    .or_else(|| block.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                ToolMeta {
                    id: id.into(),
                    repl_summary,
                    claude_poll: claude && name == "Poll",
                    described: !repl && description.is_some_and(|text| !text.trim().is_empty()),
                    repl_parent: self.repl_calls.parent(id),
                    ..card_meta(name, &input, self.cwd.as_deref())
                }
            })
            .collect()
    }

    fn pending_repl(&self, eval: u64) -> Option<&ToolMeta> {
        self.rows
            .iter()
            .chain(self.edits.rows())
            .find(|row| row.status == '?' && row.meta.repl_eval == Some(eval))
            .map(|row| &row.meta)
    }

    fn change_repl(&mut self, id: &str, change: ReplChange) -> bool {
        if let Some(row) = self.rows.iter_mut().find(|row| row.meta.id == id) {
            row.change_repl(&change) && row.meta.minimal
        } else {
            self.edits.change_repl(id, change, None, &mut self.entries)
        }
    }

    fn settle_repls(&mut self, value: &Value) {
        let result = &value["toolUseResult"];
        if result["asyncDispatched"] == true
            && let Some(id) = value
                .pointer("/message/content/0/tool_use_id")
                .and_then(Value::as_str)
            && let Some(eval) = result["evalId"].as_u64()
        {
            self.edits.finish_repls(&mut self.entries, false);
            if let Some(other) = self.pending_repl(eval).map(|repl| repl.id.clone())
                && other != id
            {
                self.change_repl(&other, ReplChange::Dispatch(None));
            }
            self.change_repl(id, ReplChange::Dispatch(Some(eval)));
        }
        let settled = super::poll_events::settled_evals(value);
        let failed_poll = value["message"]["content"]
            .as_array()
            .filter(|blocks| blocks.len() == 1 && settled.len() == 1 && result["eventCount"] == 1)
            .map(|blocks| &blocks[0])
            .filter(|block| block["type"] == "tool_result" && block["is_error"] == true)
            .and_then(|block| block["tool_use_id"].as_str());
        for (eval, failed) in settled {
            let Some(repl) = self.pending_repl(eval) else {
                continue;
            };
            let (id, name) = (repl.id.clone(), repl.repl_summary.clone());
            if let Some((poll, name)) = failed_poll.zip(name) {
                self.change_repl(poll, ReplChange::Awaited(name));
            }
            self.change_repl(&id, ReplChange::Settled(failed));
        }
    }

    fn fold_virtual_error(&mut self, id: &str) -> bool {
        let Some(eval) = self.repl_calls.errors.get(id) else {
            return false;
        };
        let parent = {
            let mut candidates = self.rows.iter().chain(self.edits.rows()).filter(|row| {
                row.accepts_inner()
                    && matches!(row.status, '?' | '✗')
                    && !matches!(row.meta.repl_error, Some(ReplError::Folded(_)))
                    && (eval.is_none() || row.meta.repl_eval == *eval)
            });
            let (Some(row), None) = (candidates.next(), candidates.next()) else {
                return false;
            };
            row.meta.id.clone()
        };
        self.change_repl(&parent, ReplChange::Error(ReplError::Folded(id.into())))
    }

    pub(super) fn tool(&mut self, key: UnitKey, meta: ToolMeta) -> Vec<Derived> {
        let mut out = Vec::new();
        match self.membership(&key) {
            Membership::Ungrouped => {}
            Membership::Closed => return out,
            Membership::Unpublished => {
                let closing = card_key(&key);
                out.push(Derived::Excluded {
                    unit_key: key,
                    reason: TOOL_CALL_CARD.into(),
                });
                if let Some((content, members)) = self.unpublished.remove(&closing) {
                    out.push(piece(closing, content, members));
                }
                return out;
            }
        }
        let known = self
            .known
            .get(&prefix(&key))
            .is_some_and(|known| known.contains(&ResultKey::parse(&key.native_key).owned()));
        let recorded = self.recorded_cards.contains(&key);
        let mut row = Row {
            key: key.clone(),
            meta,
            status: '?',
        };
        if !known
            && !recorded
            && (self.fold_virtual_error(&row.meta.id)
                || self
                    .repl_calls
                    .parents
                    .get(&row.meta.id)
                    .is_some_and(|(parent, index)| {
                        self.edits.change_repl(
                            parent,
                            ReplChange::Inner(*index, row.meta.label.clone()),
                            Some(Box::new(row.meta.clone())),
                            &mut self.entries,
                        )
                    }))
        {
            return vec![Derived::Excluded {
                unit_key: key,
                reason: TOOL_CALL_REPL.into(),
            }];
        }
        if self.rows.len() == MAX_ROWS
            || exceeds_limit(self.rows.iter().chain([&row]).map(Line::from))
        {
            out.extend(self.close());
        }
        let mode = match self.rows.first() {
            Some(first) if first.meta.minimal => Level::Minimal,
            Some(_) => Level::Detail,
            None => (self.switch)(),
        };
        row.meta.minimal = mode == Level::Minimal;
        let card = !known && (recorded || mode != Level::Off);
        if !card {
            out.extend(self.close());
            self.known
                .entry(prefix(&key))
                .or_default()
                .insert(ResultKey::parse(&key.native_key).owned());
            out.push(Derived::Excluded {
                unit_key: key,
                reason: TOOL_CALL_PANEL.into(),
            });
            return out;
        }
        if self.rows.is_empty() {
            let now = Instant::now();
            self.first_at = self.observed_at;
            let age = self
                .first_at
                .and_then(|first| {
                    let elapsed = chrono::Duration::from_std(now - self.clock.0).ok()?;
                    (self.clock.1.checked_add_signed(elapsed)? - first)
                        .to_std()
                        .ok()
                })
                .unwrap_or_default();
            self.deadline = Some(now + WINDOW.saturating_sub(age));
        }
        self.rows.push(row);
        out.push(Derived::Excluded {
            unit_key: key,
            reason: TOOL_CALL_CARD.into(),
        });
        if self.rows.len() >= MAX_CALLS {
            out.extend(self.close());
        }
        out
    }

    pub(super) fn resolve(&mut self, id: &str, failed: Option<bool>) {
        let script = self.scripts.calls.iter().find(|s| s.id == id);
        let failed = failed.filter(|_| !script.is_some_and(|s| s.stopped_by_user));
        let code = script.and_then(|s| s.first_failure).map(|(_, code)| code);
        let status = match (failed, code) {
            (Some(true), _) | (_, Some(_)) => '✗',
            (Some(false), _) => '✓',
            _ => '·',
        };
        if let Some(row) = self.rows.iter_mut().find(|row| row.meta.id == id)
            && row.meta.repl_eval.is_none()
        {
            row.status = status;
            row.meta.exit_code = code;
        }
        self.edits.resolve(id, status, code);
    }

    pub(super) fn close_turn(&mut self) -> Vec<Derived> {
        let pieces = self.close();
        self.edits.finish_repls(&mut self.entries, true);
        pieces
    }

    pub(super) fn close(&mut self) -> Vec<Derived> {
        let Some(last) = self.rows.last() else {
            return Vec::new();
        };
        let key = card_key(&last.key);
        let rows = std::mem::take(&mut self.rows);
        for row in &rows {
            self.record_member(
                prefix(&row.key),
                &ResultKey::parse(&row.key.native_key).shared(),
                Some(Membership::Closed),
            );
        }
        let members = rows.iter().map(|row| row.key.native_key.clone()).collect();
        let piece = piece(key.clone(), payload(&rows, false), members);
        self.edits.track(key, &rows, None);
        self.entries.push(CardEntry::Closed { rows });
        self.first_at = None;
        self.deadline = None;
        vec![piece]
    }

    pub(super) fn end_keys(&mut self, keys: &BTreeSet<UnitKey>) -> Vec<Derived> {
        let (ended, remaining) = std::mem::take(&mut self.rows)
            .into_iter()
            .partition(|row| keys.contains(&row.key));
        let time = (self.first_at, self.deadline);
        self.rows = ended;
        let out = self.close();
        self.rows = remaining;
        if !self.rows.is_empty() {
            (self.first_at, self.deadline) = time;
        }
        out
    }
}

#[derive(Default)]
struct Scripts {
    turn: Option<String>,
    calls: Vec<Script>,
}

#[derive(Default)]
struct Script {
    id: String,
    ended: Option<DateTime<Utc>>,
    stopped_by_user: bool,
    first_failure: Option<(Option<i64>, i64)>,
}

impl Scripts {
    fn start_turn(&mut self, value: &Value) -> bool {
        let payload = &value["payload"];
        let turn = payload["turn_id"].as_str();
        let started = payload["type"] == "task_started" && turn != self.turn.as_deref();
        if started {
            self.turn = turn.map(Into::into);
            self.calls.clear();
        }
        started
    }

    fn observe(&mut self, value: &Value, at: Option<DateTime<Utc>>) -> Option<(String, i64)> {
        let payload = &value["payload"];
        let id = payload["call_id"].as_str();
        let at_ms = at.map(|time| time.timestamp_millis());
        let known = id.and_then(|id| self.calls.iter_mut().find(|script| script.id == id));
        match (payload["type"].as_str()?, known) {
            ("custom_tool_call", None) if payload["name"] == "exec" => self.calls.push(Script {
                id: id?.into(),
                ..Script::default()
            }),
            ("custom_tool_call_output", Some(script)) if script.ended.is_none() => {
                static USER_STOP: LazyLock<Regex> = LazyLock::new(|| {
                    Regex::new(r"^aborted by user after [0-9]+\.[0-9]s$")
                        .expect("Codex exec interruption")
                });
                script.ended = Some(at.unwrap_or_default());
                script.stopped_by_user = value["type"] == "response_item"
                    && payload["output"]
                        .as_str()
                        .is_some_and(|text| USER_STOP.is_match(text));
                if script.stopped_by_user {
                    script.first_failure = script
                        .first_failure
                        .filter(|(end, _)| end.zip(at_ms).is_none_or(|(end, stop)| end < stop));
                }
            }
            ("turn_aborted", _)
                if value["type"] == "event_msg"
                    && payload["reason"] == "interrupted"
                    && payload["error"].is_null()
                    && payload["turn_id"].as_str()? == self.turn.as_deref()? =>
            {
                self.turn = None;
            }
            ("item_completed", _) => return self.command_failed(payload, at_ms),
            _ => {}
        }
        None
    }

    fn command_failed(&mut self, payload: &Value, at_ms: Option<i64>) -> Option<(String, i64)> {
        let item = &payload["item"];
        let code = item["exit_code"].as_i64()?;
        if item["type"] != "CommandExecution"
            || !is_script_command(item["id"].as_str()?)
            || code == 0
            || payload["turn_id"].as_str() != self.turn.as_deref()
        {
            return None;
        }
        let started = payload["started_at_ms"]
            .as_i64()
            .and_then(DateTime::from_timestamp_millis);
        let owner = self
            .calls
            .iter()
            .position(|script| {
                script
                    .ended
                    .is_none_or(|ended| started.is_some_and(|at| at <= ended))
            })
            .or(self.calls.len().checked_sub(1))?;
        let script = &mut self.calls[owner];
        if script.stopped_by_user {
            return None;
        }
        let completed = payload["completed_at_ms"].as_i64().or(at_ms);
        let (_, code) = *script.first_failure.get_or_insert((completed, code));
        script.ended.map(|_| (script.id.clone(), code))
    }
}

#[derive(Clone, Default)]
pub struct ReplCalls {
    seen: HashSet<(String, u64)>,
    pending: Vec<(String, u64, String)>,
    errors: HashMap<String, Option<u64>>,
    overlapped: bool,
    parents: HashMap<String, (String, u64)>,
}

impl ReplCalls {
    pub fn parent(&self, id: &str) -> Option<String> {
        self.parents.get(id).map(|(parent, _)| parent.clone())
    }

    pub fn observe(&mut self, value: &Value) {
        self.parents.clear();
        self.errors.clear();
        if value["type"] == "data-flow-records" {
            let live = value["snapshot"] != true;
            for call in value["records"].as_array().into_iter().flatten() {
                self.record(call, live);
            }
        } else if value["type"] == "assistant" && value["isVirtual"] == true {
            let content = value.pointer("/message/content").and_then(Value::as_array);
            for block in content.into_iter().flatten() {
                if let (Some(id), Some(name)) = (block["id"].as_str(), block["name"].as_str()) {
                    if let Some((parent, index)) = self.proven_parent(name) {
                        self.parents.insert(id.into(), (parent, index));
                    } else if block["type"] == "tool_use"
                        && name == "REPL"
                        && id.starts_with("repl-error-")
                    {
                        self.errors.insert(
                            id.into(),
                            block.pointer("/input/evalId").and_then(Value::as_u64),
                        );
                    }
                }
            }
        }
    }

    fn record(&mut self, call: &Value, live: bool) {
        if let (Some(parent), Some(index), Some(name)) = (
            call["tool_use_id"].as_str(),
            call["inner_call_index"].as_u64(),
            call["tool_name"].as_str(),
        ) && self.seen.insert((parent.into(), index))
            && live
        {
            self.overlapped |= self.pending.iter().any(|(other, _, _)| other != parent);
            self.pending.push((parent.into(), index, name.into()));
        }
    }

    fn proven_parent(&mut self, name: &str) -> Option<(String, u64)> {
        let at = self.pending.iter().position(|(_, _, call)| call == name)?;
        let (parent, index, _) = self.pending.remove(at);
        let proven = !self.overlapped;
        self.overlapped &= !self.pending.is_empty();
        proven.then_some((parent, index))
    }
}

fn piece(unit_key: UnitKey, payload: String, tool_card_members: Vec<String>) -> Derived {
    Derived::Piece(PieceWork {
        tool_card_members,
        unit_key,
        index: 0,
        payload,
        summary: None,
        notice_origin: None,
        reply: None,
    })
}

fn card_meta(name: &str, input: &str, cwd: Option<&str>) -> ToolMeta {
    let summary = safe_tool_summary(name, input, cwd);
    let (skill, detail) = tool_card_extras(name, input, summary.as_deref());
    ToolMeta {
        label: tool_class(name),
        summary,
        skill,
        detail,
        ..ToolMeta::default()
    }
}

pub fn render_activity_tool(name: &str, input: &str, cwd: Option<&str>, status: char) -> String {
    let mut tools = ActivityTools::new(false, Level::Detail);
    tools.push(name, input, cwd, Some(status), None, None);
    tools.render(false)
}

pub(crate) struct ActivityTools {
    rows: Vec<(ToolMeta, Option<char>)>,
    claude: bool,
    level: Level,
}

impl ActivityTools {
    pub(crate) fn new(claude: bool, level: Level) -> Self {
        Self {
            rows: Vec::new(),
            claude,
            level,
        }
    }

    pub(crate) fn full(&self) -> bool {
        self.rows.len() >= MAX_CALLS
    }

    pub(crate) fn push(
        &mut self,
        name: &str,
        input: &str,
        cwd: Option<&str>,
        result: Option<char>,
        exit_code: Option<i64>,
        fallback_title: Option<&str>,
    ) {
        let mut meta = card_meta(name, input, cwd);
        meta.exit_code = exit_code;
        meta.minimal = self.level == Level::Minimal;
        meta.claude_poll = self.claude && name == "Poll";
        meta.summary = meta.summary.or_else(|| {
            let title = fallback_title?.trim();
            if title.eq_ignore_ascii_case(name) || title.eq_ignore_ascii_case(&meta.label) {
                return None;
            }
            description_text(title, true).map(|text| format!("{} · {text}", meta.label))
        });
        self.rows.push((meta, result));
    }

    fn lines(&self) -> impl Iterator<Item = Line<'_>> + Clone {
        self.rows.iter().map(|(meta, result)| Line {
            meta,
            result: *result,
        })
    }

    pub(crate) fn fits(&self, first_ms: Option<i64>, next_ms: Option<i64>) -> bool {
        !window_expired(
            first_ms.and_then(DateTime::from_timestamp_millis),
            next_ms.and_then(DateTime::from_timestamp_millis),
        ) && !exceeds_limit(self.lines())
    }

    pub(crate) fn pop(&mut self) {
        self.rows.pop();
    }

    pub(crate) fn render(&self, posted: bool) -> String {
        render_payload(self.lines(), posted)
    }
}

pub(crate) fn render_activity_thought(text: &str, stream: bool) -> Vec<String> {
    use crate::domain::message_split::{
        DISCORD_MSG_LIMIT, discord_message_units, split_message_with_limit,
    };
    use crate::domain::tool_summary::safe_section;
    use crate::services::tui_o::shadow::{
        IDENTITY_VERSION, THINKING_LABEL, unit_plan::split_thinking,
    };

    let Some(masked) = safe_section(text) else {
        return Vec::new();
    };
    if stream {
        return split_thinking(&masked, IDENTITY_VERSION)
            .0
            .into_iter()
            .map(|(text, _)| text)
            .collect();
    }
    let limit = DISCORD_MSG_LIMIT - discord_message_units(THINKING_LABEL);
    split_message_with_limit(masked.trim(), limit)
        .into_iter()
        .filter(|piece| !piece.trim().is_empty())
        .map(|piece| format!("{THINKING_LABEL}{piece}"))
        .collect()
}

fn payload(rows: &[Row], posted: bool) -> String {
    render_payload(rows.iter().map(Line::from), posted)
}

fn render_payload<'a>(rows: impl Iterator<Item = Line<'a>> + Clone, posted: bool) -> String {
    let mut payload = render(rows.clone(), Layout::Full);
    for layout in [Layout::Plain, Layout::Labels] {
        if units(&payload) > MAX_UNITS {
            payload = render(rows.clone(), layout);
        }
    }
    if units(&payload) > MAX_UNITS {
        let visible = rows
            .clone()
            .filter(|row| !row.hidden_poll() && !row.hidden_inner())
            .count();
        payload = format!("-# ▸ 도구 {visible}개");
    }
    if posted && payload.is_empty() {
        payload = render(rows, Layout::PostedPoll);
    }
    payload
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

#[derive(Clone, Copy)]
struct Line<'a> {
    meta: &'a ToolMeta,
    result: Option<char>,
}

impl<'a> From<&'a Row> for Line<'a> {
    fn from(row: &'a Row) -> Self {
        Self {
            meta: &row.meta,
            result: match row.status {
                '?' => None,
                '·' => Some('?'),
                status => Some(status),
            },
        }
    }
}

impl Line<'_> {
    fn mark(&self) -> char {
        self.result.unwrap_or('?')
    }

    fn hidden_poll(&self) -> bool {
        let quiet = self.mark() == '✓' || self.meta.minimal && self.mark() == '?';
        self.meta.claude_poll && quiet && self.meta.summary.is_none()
    }

    fn hidden_inner(&self) -> bool {
        self.meta.minimal && self.meta.repl_parent.is_some()
    }

    fn is_repl(&self) -> bool {
        self.meta.label == "REPL" && self.meta.repl_parent.is_none()
    }
}

#[derive(Clone, Copy)]
enum Layout {
    Boundary,
    Full,
    Plain,
    Labels,
    PostedPoll,
}

impl Layout {
    fn includes(self, row: &Line<'_>) -> bool {
        matches!(self, Self::Boundary | Self::PostedPoll) || !row.hidden_poll()
    }

    fn summary<'a>(self, row: &Line<'a>) -> Option<&'a str> {
        let meta = row.meta;
        match self {
            Self::Boundary => meta.summary.as_deref(),
            Self::Full | Self::Plain => {
                let detail = meta
                    .detail
                    .as_deref()
                    .filter(|_| matches!(self, Self::Full));
                let repl = meta.repl_summary.as_deref();
                repl.or(detail).or(meta.summary.as_deref())
            }
            Self::Labels | Self::PostedPoll => None,
        }
    }

    fn label(self, row: &Line<'_>) -> String {
        match (self, &row.meta.skill) {
            (Self::Boundary, _) | (_, None) => row.meta.label.clone(),
            (_, Some(skill)) => format!("{} {skill}", row.meta.label),
        }
    }
}

fn fold_repl_calls(rows: &mut Vec<Line<'_>>) -> Option<String> {
    let mut repls = rows.iter().filter(|row| row.is_repl());
    let repl = repls.next()?.meta;
    if repls.next().is_some() {
        return None;
    }
    let mut counts: Vec<(&str, usize)> = Vec::new();
    let folded = |row: &Line<'_>| {
        row.meta.label != "REPL"
            && (row.result == Some('✓') || row.hidden_inner())
            && row.meta.repl_parent.as_ref() == Some(&repl.id)
    };
    let early = rows
        .iter()
        .filter(|row| folded(row))
        .map(|row| &row.meta.label);
    for label in early.chain(repl.repl_calls.iter().map(|(_, label)| label)) {
        match counts.iter_mut().find(|(seen, _)| *seen == label.as_str()) {
            Some((_, count)) => *count += 1,
            None => counts.push((label, 1)),
        }
    }
    rows.retain(|row| !folded(row));
    let counts: Vec<_> = counts
        .into_iter()
        .map(|(label, count)| format!("{} {count}", label.replace('_', "\\_")))
        .collect();
    (!counts.is_empty()).then(|| format!("({})", counts.join(" · ")))
}

fn render<'a>(rows: impl Iterator<Item = Line<'a>>, layout: Layout) -> String {
    let mut rows: Vec<_> = rows.collect();
    let folded = match layout {
        Layout::Boundary => None,
        _ => fold_repl_calls(&mut rows),
    };
    if !matches!(layout, Layout::Boundary) {
        rows.retain(|row| !row.hidden_inner());
    }
    let mut lines = Vec::new();
    let mut at = 0;
    while let Some(row) = rows.get(at) {
        if !layout.includes(row) {
            at += 1;
            continue;
        }
        let summary = layout.summary(row);
        let mut count = 1;
        if !matches!(layout, Layout::Boundary) && matches!(row.result, Some('✓' | '?')) {
            while rows.get(at + count).is_some_and(|next| {
                layout.includes(next)
                    && next.result == row.result
                    && layout.label(next) == layout.label(row)
                    && layout.summary(next) == summary
            }) {
                count += 1;
            }
        }
        let mut label = layout.label(row).replace('_', "\\_");
        if count > 1 {
            label.push_str(&format!(" ×{count}"));
        }
        let summary = summary
            .filter(|text| !text.chars().any(char::is_control) && !text.contains("://"))
            .map(|text| format!("  {text}"))
            .unwrap_or_default();
        let calls = match &folded {
            Some(calls) if row.is_repl() && summary.is_empty() => format!("  {calls}"),
            Some(calls) if row.is_repl() => format!(" {calls}"),
            _ if row.result == Some('✗') && summary.is_empty() => {
                let parent = row.meta.repl_parent.as_ref();
                let owner = rows.iter().find(|p| Some(&p.meta.id) == parent);
                let name = owner.and_then(|p| p.meta.repl_summary.as_ref());
                match (name, row.meta.exit_code) {
                    (Some(name), _) => format!("  {name}"),
                    (_, Some(code)) => format!("  exit {code}"),
                    _ => String::new(),
                }
            }
            _ => String::new(),
        };
        lines.push(format!("-# ▸ {label}{summary}{calls}  {}", row.mark()));
        at += count;
    }
    lines.join("\n")
}

#[cfg(test)]
#[path = "tool_card_known_tests.rs"]
mod known_tests;

#[cfg(test)]
#[path = "tool_card_codex_result_tests.rs"]
mod codex_result_tests;
