//! Bounded tool runs. Only native record boundaries close a run, so replay needs no toggle log.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::Value;

use super::pieces::{Derived, PieceWork, TOOL_CALL_CARD, TOOL_CALL_PANEL};
use crate::domain::tool_summary::{class as tool_class, description_text, safe_tool_summary};
use crate::services::tui_o::shadow::{ShadowProvider, UnitKey};

pub struct ToolCardInputs {
    pub known: BTreeSet<UnitKey>,
    pub recorded_cards: BTreeSet<UnitKey>,
    pub switch: Arc<dyn Fn() -> bool + Send + Sync>,
}

pub(super) struct ToolCardRun {
    inputs: ToolCardInputs,
    rows: Vec<Row>,
    cwd: Option<String>,
}

pub(super) struct ToolMeta {
    id: String,
    label: String,
    summary: Option<String>,
    projection: ToolProjection,
}

enum ToolProjection {
    Ordinary,
    ClaudeRepl(Option<String>),
    ClaudeVirtual,
    ClaudePoll,
}

struct Row {
    key: UnitKey,
    meta: ToolMeta,
    status: char,
}

impl ToolCardRun {
    pub(super) fn new(inputs: ToolCardInputs) -> Self {
        Self {
            inputs,
            rows: Vec::new(),
            cwd: None,
        }
    }

    pub(super) fn has_pending_projection_probe(&self) -> bool {
        !self.rows.is_empty()
    }

    pub(super) fn observe(&mut self, value: &Value) {
        let cwd = value
            .get("cwd")
            .or_else(|| value.get("payload")?.get("cwd"));
        if let Some(cwd) = cwd.and_then(Value::as_str) {
            self.cwd = Some(cwd.into());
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
                let projection = match (provider, name) {
                    (ShadowProvider::Claude, _) if value["isVirtual"] == true => {
                        ToolProjection::ClaudeVirtual
                    }
                    (ShadowProvider::Claude, "REPL") => ToolProjection::ClaudeRepl(
                        block
                            .pointer("/input/description")
                            .and_then(Value::as_str)
                            .and_then(|description| description_text(description, true)),
                    ),
                    (ShadowProvider::Claude, "Poll") => ToolProjection::ClaudePoll,
                    _ => ToolProjection::Ordinary,
                };
                let input = ["arguments", "input", "action"]
                    .iter()
                    .find_map(|field| block.get(*field));
                let input = match input {
                    Some(Value::String(text)) => text.clone(),
                    Some(value) => value.to_string(),
                    None => String::new(),
                };
                ToolMeta {
                    id: block
                        .get("call_id")
                        .or_else(|| block.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                    label: tool_class(name),
                    summary: safe_tool_summary(name, &input, self.cwd.as_deref()),
                    projection,
                }
            })
            .collect()
    }

    pub(super) fn tool(&mut self, key: UnitKey, meta: ToolMeta) -> Vec<Derived> {
        let mut out = Vec::new();
        let known = self.inputs.known.contains(&key);
        let row = Row {
            key: key.clone(),
            meta,
            status: '?',
        };
        if self.rows.len() == 14
            || units(&render(self.rows.iter().chain([&row]), Layout::Boundary)) > 1800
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
        self.rows.push(row);
        out.push(Derived::Excluded {
            unit_key: key,
            reason: TOOL_CALL_CARD.into(),
        });
        out
    }

    pub(super) fn result(&mut self, id: &str, failed: bool) -> Vec<Derived> {
        self.resolve(id, if failed { '✗' } else { '✓' })
    }

    pub(super) fn result_unknown(&mut self, id: &str) -> Vec<Derived> {
        self.resolve(id, '·')
    }

    fn resolve(&mut self, id: &str, status: char) -> Vec<Derived> {
        if let Some(row) = self.rows.iter_mut().find(|row| row.meta.id == id) {
            row.status = status;
        }
        if self.rows.len() >= 8 && self.rows.iter().all(|row| row.status != '?') {
            self.close()
        } else {
            Vec::new()
        }
    }

    pub(super) fn close(&mut self) -> Vec<Derived> {
        let Some(last) = self.rows.last() else {
            return Vec::new();
        };
        let mut unit_key = last.key.clone();
        unit_key.native_key.push_str("#card");
        let mut payload = render(self.rows.iter(), Layout::Full);
        if units(&payload) > 1800 {
            payload = render(self.rows.iter(), Layout::Labels);
        }
        if units(&payload) > 1800 {
            let visible = self.rows.iter().filter(|row| !row.hidden_poll()).count();
            payload = format!("-# ▸ 도구 {visible}개");
        }
        self.rows.clear();
        // Keep the closing key even when no lines are visible. Delivery settles a fresh
        // empty card, while an older Prepared at that key still owns its saved bytes.
        vec![Derived::Piece(PieceWork {
            output_origin: None,
            unit_key,
            index: 0,
            payload,
            notice_origin: None,
            reply: None,
        })]
    }

    pub(super) fn end_keys(&mut self, keys: &BTreeSet<UnitKey>) -> Vec<Derived> {
        let (ended, remaining) = std::mem::take(&mut self.rows)
            .into_iter()
            .partition(|row| keys.contains(&row.key));
        self.rows = ended;
        let out = self.close();
        self.rows = remaining;
        out
    }
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

impl Row {
    fn hidden_poll(&self) -> bool {
        matches!(self.meta.projection, ToolProjection::ClaudePoll)
            && self.status == '✓'
            && self.meta.summary.is_none()
    }
}

#[derive(Clone, Copy)]
enum Layout {
    // Measure the original rows and summaries to preserve existing card identities.
    Boundary,
    Full,
    Labels,
}

impl Layout {
    fn includes(self, row: &Row) -> bool {
        matches!(self, Self::Boundary) || !row.hidden_poll()
    }

    fn summary(self, row: &Row) -> Option<&str> {
        match (self, &row.meta.projection) {
            (Self::Full, ToolProjection::ClaudeRepl(Some(summary))) => Some(summary),
            (Self::Labels, _) => None,
            _ => row.meta.summary.as_deref(),
        }
    }
}

struct ReplFold {
    children: std::ops::Range<usize>,
    counts: String,
}

fn fold_repl(rows: &[&Row]) -> Option<ReplFold> {
    let mut repls = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| matches!(row.meta.projection, ToolProjection::ClaudeRepl(_)));
    let (end, repl) = repls.next()?;
    // The transcript has no parent ID for virtual calls. Require a single resolved REPL.
    if repls.next().is_some() || !matches!(repl.status, '✓' | '✗') {
        return None;
    }
    let start = rows[..end]
        .iter()
        .rposition(|row| !matches!(row.meta.projection, ToolProjection::ClaudeVirtual))
        .map_or(0, |index| index + 1);
    let children = start..end;
    let mut counts = BTreeMap::new();
    for row in &rows[children.clone()] {
        if row.status == '✓' {
            *counts.entry(row.meta.label.as_str()).or_insert(0) += 1;
        }
    }
    if counts.is_empty() {
        return None;
    }
    let counts = counts
        .into_iter()
        .map(|(label, count)| format!("{} {count}", label.replace('_', "\\_")))
        .collect::<Vec<_>>()
        .join(" · ");
    Some(ReplFold { children, counts })
}

fn render<'a>(rows: impl Iterator<Item = &'a Row>, layout: Layout) -> String {
    let rows: Vec<_> = rows.collect();
    let fold = match layout {
        Layout::Boundary => None,
        Layout::Full | Layout::Labels => fold_repl(&rows),
    };
    let includes = |at, row: &Row| {
        layout.includes(row)
            && !fold
                .as_ref()
                .is_some_and(|fold| fold.children.contains(&at) && row.status == '✓')
    };
    let folded_counts = |at| {
        fold.as_ref()
            .filter(|fold| fold.children.end == at)
            .map(|fold| fold.counts.as_str())
    };
    let mut lines = Vec::new();
    let mut at = 0;
    while let Some(row) = rows.get(at) {
        if !includes(at, row) {
            at += 1;
            continue;
        }
        let summary = layout.summary(row);
        let mut count = 1;
        if matches!(row.status, '✓' | '·') && folded_counts(at).is_none() {
            while rows.get(at + count).is_some_and(|next| {
                includes(at + count, next)
                    && folded_counts(at + count).is_none()
                    && next.status == row.status
                    && next.meta.label == row.meta.label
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
        let counts = folded_counts(at)
            .map(|counts| {
                let space = if summary.is_empty() { "  " } else { " " };
                format!("{space}({counts})")
            })
            .unwrap_or_default();
        lines.push(format!(
            "-# ▸ {}{count_label}{summary}{counts}  {}",
            row.meta.label.replace('_', "\\_"),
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
