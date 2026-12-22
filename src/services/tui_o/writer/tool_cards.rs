use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;
use tokio::time::Instant;

use super::pieces::{Derived, PieceWork, TOOL_CALL_CARD, TOOL_CALL_PANEL};
use crate::domain::tool_summary::{
    class as tool_class, description_text, safe_tool_summary, tool_card_extras,
};
use crate::services::tui_o::shadow::{ShadowProvider, UnitKey};
pub(super) use crate::services::tui_o::store::ledger::tool_cards::ToolMeta;
use crate::services::tui_o::store::ledger::{
    LedgerState,
    tool_cards::{Row, card_key},
};

pub(super) mod edits;
use edits::Edits;

const WINDOW: Duration = Duration::from_secs(2);
const MAX_CALLS: usize = 8;
const MAX_ROWS: usize = 14;
const MAX_UNITS: usize = 1800;

pub struct ToolCardInputs {
    pub known: BTreeSet<UnitKey>,
    pub recorded_cards: BTreeSet<UnitKey>,
    pub switch: Arc<dyn Fn() -> bool + Send + Sync>,
}

pub(super) struct ToolCardRun {
    inputs: ToolCardInputs,
    rows: Vec<Row>,
    cwd: Option<String>,
    clock: (Instant, DateTime<Utc>),
    observed_at: Option<DateTime<Utc>>,
    first_at: Option<DateTime<Utc>>,
    deadline: Option<Instant>,
    recorded: HashMap<UnitKey, bool>,
    unpublished: HashMap<UnitKey, (String, Vec<String>)>,
    pub(super) closed: Vec<Vec<Row>>,
    pub(super) edits: Edits,
}

impl ToolCardRun {
    pub(super) fn new(inputs: ToolCardInputs) -> Self {
        Self {
            inputs,
            rows: Vec::new(),
            cwd: None,
            clock: (Instant::now(), Utc::now()),
            observed_at: None,
            first_at: None,
            deadline: None,
            recorded: HashMap::new(),
            unpublished: HashMap::new(),
            closed: Vec::new(),
            edits: Edits::default(),
        }
    }

    pub(super) fn projection_debt(&self) -> usize {
        usize::from(!self.rows.is_empty()) + self.closed.len() + self.edits.dirty()
    }

    pub(super) fn restore(&mut self, ledger: &LedgerState) {
        for (key, card) in ledger.tool_cards() {
            let posted = ledger.tool_card_message(key).is_some();
            let unpublished = !posted && ledger.excluded(key).is_none();
            self.recorded
                .extend(card.members.iter().cloned().map(|key| (key, unpublished)));
            if unpublished {
                let content = ledger.latest_piece(key, 0).map_or_else(
                    || payload(&card.original, false),
                    |(_, piece)| piece.payload.clone(),
                );
                let members = card.members.iter().map(|member| member.native_key.clone());
                self.unpublished
                    .insert(key.clone(), (content, members.collect()));
            }
            self.edits.track(key.clone(), &card.original, &card.edited);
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
        if self
            .first_at
            .zip(self.observed_at)
            .is_some_and(|(first, now)| (now - first).to_std().is_ok_and(|age| age >= WINDOW))
        {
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
            ShadowProvider::Antigravity => Vec::new(),
        };
        blocks
            .into_iter()
            .map(|block| {
                let name = block["name"].as_str().unwrap_or("");
                let claude = provider == ShadowProvider::Claude;
                let repl_summary = if claude && name == "REPL" {
                    block
                        .pointer("/input/description")
                        .and_then(Value::as_str)
                        .and_then(|description| description_text(description, true))
                } else {
                    None
                };
                let input = ["arguments", "input", "action"]
                    .iter()
                    .find_map(|field| block.get(*field));
                let input = match input {
                    Some(Value::String(text)) => text.clone(),
                    Some(value) => value.to_string(),
                    None => String::new(),
                };
                let summary = safe_tool_summary(name, &input, self.cwd.as_deref());
                let (skill, detail) = tool_card_extras(name, &input, summary.as_deref());
                ToolMeta {
                    id: block
                        .get("call_id")
                        .or_else(|| block.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                    label: tool_class(name),
                    summary,
                    repl_summary,
                    skill,
                    detail,
                    claude_poll: claude && name == "Poll",
                }
            })
            .collect()
    }

    pub(super) fn tool(&mut self, key: UnitKey, meta: ToolMeta) -> Vec<Derived> {
        let mut out = Vec::new();
        if let Some(unpublished) = self.recorded.get(&key) {
            if *unpublished {
                let closing = card_key(&key);
                out.push(Derived::Excluded {
                    unit_key: key,
                    reason: TOOL_CALL_CARD.into(),
                });
                if let Some((content, members)) = self.unpublished.remove(&closing) {
                    out.push(piece(closing, content, members));
                }
            }
            return out;
        }
        let known = self.inputs.known.contains(&key);
        let row = Row {
            key: key.clone(),
            meta,
            status: '?',
        };
        if self.rows.len() == MAX_ROWS
            || units(&render(
                self.rows.iter().chain([&row]).map(Line::from),
                Layout::Boundary,
            )) > MAX_UNITS
        {
            out.extend(self.close());
        }
        // Recorded Card and NonCard dispositions precede today's switch, including global off.
        let card = !known
            && (self.inputs.recorded_cards.contains(&key)
                || !self.rows.is_empty()
                || (self.inputs.switch)());
        if !card {
            out.extend(self.close());
            self.inputs.known.insert(key.clone());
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
        let status = match failed {
            Some(true) => '✗',
            Some(false) => '✓',
            None => '·',
        };
        if let Some(row) = self.rows.iter_mut().find(|row| row.meta.id == id) {
            row.status = status;
        }
        self.edits.resolve(id, status);
    }

    pub(super) fn close(&mut self) -> Vec<Derived> {
        let Some(last) = self.rows.last() else {
            return Vec::new();
        };
        let key = card_key(&last.key);
        let rows = std::mem::take(&mut self.rows);
        self.recorded
            .extend(rows.iter().map(|row| (row.key.clone(), false)));
        let members = rows.iter().map(|row| row.key.native_key.clone()).collect();
        let piece = piece(key.clone(), payload(&rows, false), members);
        self.edits.track(key, &rows, &[]);
        self.closed.push(rows);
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

fn piece(unit_key: UnitKey, payload: String, tool_card_members: Vec<String>) -> Derived {
    Derived::Piece(PieceWork {
        tool_card_members,
        output_origin: None,
        unit_key,
        index: 0,
        payload,
        notice_origin: None,
        reply: None,
    })
}

#[cfg(unix)]
pub(crate) fn render_activity_tool(
    name: &str,
    input: &str,
    cwd: Option<&str>,
    status: char,
) -> String {
    let summary = safe_tool_summary(name, input, cwd);
    let (skill, detail) = tool_card_extras(name, input, summary.as_deref());
    let meta = ToolMeta {
        id: String::new(),
        label: tool_class(name),
        summary,
        repl_summary: None,
        skill,
        detail,
        claude_poll: false,
    };
    render_payload(
        std::iter::once(Line {
            meta: &meta,
            status,
        }),
        false,
    )
}

#[cfg(unix)]
pub(crate) fn render_activity_thought(text: &str) -> Vec<String> {
    use crate::domain::message_split::{
        DISCORD_MSG_LIMIT, discord_message_units, split_message_with_limit,
    };
    use crate::domain::tool_summary::safe_section;
    use crate::services::tui_o::shadow::THINKING_LABEL;

    let Some(masked) = safe_section(text) else {
        return Vec::new();
    };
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
        let visible = rows.clone().filter(|row| !row.hidden_poll()).count();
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
    status: char,
}

impl<'a> From<&'a Row> for Line<'a> {
    fn from(row: &'a Row) -> Self {
        Self {
            meta: &row.meta,
            status: row.status,
        }
    }
}

impl Line<'_> {
    fn hidden_poll(&self) -> bool {
        self.meta.claude_poll && self.status == '✓' && self.meta.summary.is_none()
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

fn render<'a>(rows: impl Iterator<Item = Line<'a>>, layout: Layout) -> String {
    let rows: Vec<_> = rows.collect();
    let mut lines = Vec::new();
    let mut at = 0;
    while let Some(row) = rows.get(at) {
        if !layout.includes(row) {
            at += 1;
            continue;
        }
        let summary = layout.summary(row);
        let mut count = 1;
        if !matches!(layout, Layout::Boundary) && matches!(row.status, '✓' | '·') {
            while rows.get(at + count).is_some_and(|next| {
                layout.includes(next)
                    && next.status == row.status
                    && layout.label(next) == layout.label(row)
                    && layout.summary(next) == summary
            }) {
                count += 1;
            }
        }
        let count_label = if count > 1 {
            format!(" ×{count}")
        } else {
            String::new()
        };
        let summary = summary
            .filter(|text| !text.chars().any(char::is_control) && !text.contains("://"))
            .map(|text| format!("  {text}"))
            .unwrap_or_default();
        lines.push(format!(
            "-# ▸ {}{count_label}{summary}  {}",
            layout.label(row).replace('_', "\\_"),
            row.status
        ));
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

#[cfg(test)]
#[path = "tool_card_accuracy_tests.rs"]
mod accuracy_tests;
