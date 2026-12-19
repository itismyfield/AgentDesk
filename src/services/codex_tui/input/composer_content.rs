use super::composer_status::{
    DimRead, SCAN_ROWS, action_banner_above, compact_body_is_fully_dim, composer_footer,
    default_context_footer, guarded_modal, last_prompt, line_is_codex_compact_prompt_marker,
    line_is_codex_compact_status_line, line_is_codex_fast_context_status,
    line_is_codex_model_first_status, line_is_legacy_codex_prompt, modal_header,
    pane_has_interactive_modal, recent, short_composer_footer, shown_dim,
};
use crate::services::tui_input::ansi::strip_ansi_escape_sequences;

const ACTIVE_TURN_ROWS: usize = 6;
const COMPOSER_EDGE_BOTTOM_WINDOW: usize = 6;
const FOOTER_HINT_BOTTOM_WINDOW: usize = 5;
const COMPOSER_FOOTER_ADJACENCY_LINES: usize = 3;
pub(in crate::services::codex_tui) const MAX_COMPOSER_ROWS: usize = 40;

fn anchors(recent: &[&str]) -> Option<usize> {
    let footer = recent
        .iter()
        .take(FOOTER_HINT_BOTTOM_WINDOW)
        .position(|line| line_is_codex_footer_hint(line))?;
    let edge = recent
        .iter()
        .take(COMPOSER_EDGE_BOTTOM_WINDOW)
        .position(|line| line_is_codex_composer_edge(line))?;
    (edge.checked_sub(footer)? <= COMPOSER_FOOTER_ADJACENCY_LINES).then_some(edge)
}

pub(super) fn composer_ready(pane: &str, dim: bool) -> bool {
    let rows = recent(pane, SCAN_ROWS, |line| line.trim_end());
    !rows.is_empty()
        && active_turn_marker(&rows).is_none()
        && !pane_has_interactive_modal(pane)
        && (dim
            || compact_composer_prompt(&rows)
                .is_some_and(|prompt| line_is_legacy_codex_prompt(rows[prompt]))
            || anchors(&rows).is_some())
}

fn active_turn_marker<'a>(rows: &[&'a str]) -> Option<&'a str> {
    rows.iter()
        .copied()
        .take(ACTIVE_TURN_ROWS)
        .find(|line| {
            let line = line.trim_start();
            line.starts_with(['•', '◦'])
                && (line.contains("esc to interrupt") || line.contains("Esc to interrupt"))
        })
        .map(|line| line.trim())
}

pub(super) fn recent_codex_active_turn_marker(pane: &str) -> Option<&str> {
    active_turn_marker(&recent(pane, SCAN_ROWS, |line| line.trim_end()))
}

pub(crate) fn pane_has_codex_active_turn_in_pane(pane: &str) -> bool {
    recent_codex_active_turn_marker(pane).is_some()
}
/// What the active composer holds. Only `Empty` shows that a write lands on nothing a person typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerContent {
    Empty,
    Draft,
    Unread,
}

pub(super) struct ComposerBounds {
    pub(super) prompt_at: usize,
    pub(super) top: usize,
    pub(super) content: ComposerContent,
}

pub(super) fn compact_composer(pane: &str, plain: &str) -> Option<ComposerBounds> {
    let lines: Vec<&str> = plain.lines().map(|line| line.trim_end()).collect();
    let shown: Vec<usize> = (0..lines.len())
        .rev()
        .filter(|&i| !lines[i].trim_matches(blank).is_empty())
        .take(3)
        .collect();
    let rows: Vec<&str> = shown.iter().map(|&i| lines[i]).collect();
    let (prompt_at, top) = if let Some(prompt) = compact_composer_prompt(&rows) {
        let at = shown[prompt];
        let gap = shown[prompt - 1] - at;
        if (at > 0 && !lines[at - 1].trim_matches(blank).is_empty())
            || (default_context_footer(rows[prompt - 1]).is_some() && !(2..=9).contains(&gap))
        {
            return None;
        }
        (at, at)
    } else {
        let (footer, status) = composer_footer(shown.iter().map(|&at| (at, lines[at])))?;
        if footer < 3
            || !line_is_codex_fast_context_status(status)
            || guarded_modal(plain, Some(footer - 3))
            || action_banner_above(&lines, footer - 3)
        {
            return None;
        }
        let edge = lines[footer - 1];
        if edge != lines[footer - 3]
            || !line_is_codex_composer_edge(edge)
            || !edge.chars().all(|ch| ch == '─')
        {
            return None;
        }
        (footer - 2, footer - 3)
    };
    let preceding: Vec<_> = lines[..top]
        .iter()
        .rev()
        .copied()
        .filter(|line| !line.is_empty())
        .take(ACTIVE_TURN_ROWS)
        .collect();
    if active_turn_marker(&preceding).is_some() {
        return None;
    }
    let input = lines[prompt_at].strip_prefix('›')?;
    let empty = input.trim_matches(blank).is_empty()
        || pane
            .lines()
            .nth(prompt_at)
            .is_some_and(compact_body_is_fully_dim);
    Some(ComposerBounds {
        prompt_at,
        top,
        content: if empty {
            ComposerContent::Empty
        } else {
            ComposerContent::Draft
        },
    })
}

const PLACEHOLDERS: [&str; 2] = [
    "Ask Codex to do anything",
    "Use /skills to list available skills",
];

fn blank(ch: char) -> bool {
    ch.is_whitespace() || ch == '\u{00a0}'
}

pub fn active_composer_content_in_pane(pane: &str) -> ComposerContent {
    let plain = strip_ansi_escape_sequences(pane);
    if pane_has_codex_active_turn_in_pane(&plain) || pane_has_interactive_modal(&plain) {
        return ComposerContent::Unread;
    }
    compact_composer(pane, &plain).map_or(ComposerContent::Unread, |composer| composer.content)
}

pub struct BoxedComposerEvidence {
    pub boxed: bool,
    pub active: bool,
    pub modal: bool,
    pub draft: bool,
    pub empty_ready: bool,
}

pub fn boxed_composer_evidence(pane: &str) -> BoxedComposerEvidence {
    let plain = strip_ansi_escape_sequences(pane);
    let mut tail = plain
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let shape = (tail.next(), tail.next(), tail.next(), tail.next());
    let boxed = matches!(
        shape,
        (Some(_), Some(bottom), Some(body), Some(top))
            if bottom.starts_with('╰') && bottom.ends_with('╯')
                    && body.starts_with('│') && body.ends_with('│')
                    && top.starts_with('╭') && top.ends_with('╮')
    );
    let empty_boxed = boxed
        && shape.0.is_some_and(editing_footer)
        && shape.2.is_some_and(|body| {
            body.strip_prefix('│')
                .and_then(|body| body.strip_suffix('│'))
                .is_some_and(|body| body.trim() == "▌")
        });
    let active = pane_has_codex_active_turn_in_pane(&plain) || submission_busy_in_pane(&plain);
    let state = submission(pane, &plain);
    let modal = state.modal
        || pane_has_interactive_modal(&plain)
        || super::composer_status::owned_overlay(&plain);
    BoxedComposerEvidence {
        boxed,
        active,
        modal,
        draft: state.draft,
        empty_ready: empty_boxed && state.ready && !active && !modal,
    }
}

pub(crate) fn active_composer_visible_prompt_draft_in_pane(pane: &str) -> Option<&str> {
    let rows = recent(pane, SCAN_ROWS, |line| line.trim_end());
    if let Some(prompt) = compact_composer_prompt(&rows) {
        return codex_visible_prompt_draft_text(rows[prompt]);
    }
    let start = anchors(&rows)? + 1;
    let end = start
        + rows[start..]
            .iter()
            .position(|line| line_is_codex_composer_edge(line))?;
    rows[start..end]
        .iter()
        .find_map(|line| codex_composer_body_draft_text(line))
}

pub(super) fn pane_has_dim_composer(pane: &str, plain: &str) -> bool {
    let Some((at, body)) = composer_draft(pane, plain) else {
        return false;
    };
    plain
        .lines()
        .nth(at)
        .is_some_and(|line| line.starts_with('›'))
        && (body.is_empty() || dim_hint(pane, at, &body))
}

fn compact_composer_prompt(recent: &[&str]) -> Option<usize> {
    let (status, footer) = composer_footer(recent.iter().copied().enumerate())?;
    let prompt = recent.get(status + 1)?;
    (line_is_codex_compact_prompt_marker(prompt)
        && (line_is_codex_compact_status_line(footer)
            || line_is_codex_fast_context_status(footer)
            || (short_composer_footer(footer) && !line_is_legacy_codex_prompt(prompt))
            || default_context_footer(footer).is_some_and(|idle| {
                idle == prompt.trim().strip_prefix('›').is_some_and(|body| {
                    body.trim().is_empty() || PLACEHOLDERS.contains(&body.trim())
                })
            })))
    .then_some(status + 1)
}

fn composer_draft(pane: &str, plain: &str) -> Option<(usize, String)> {
    let raw: Vec<&str> = pane.lines().collect();
    let lines: Vec<&str> = plain.lines().collect();
    let (last, footer) = composer_footer(lines.iter().copied().enumerate().rev())?;
    if lines[last].starts_with('›') && compact_body_is_fully_dim(raw[last]) {
        let at = last;
        let body = lines[at].strip_prefix('›')?.trim();
        let header = lines[..at]
            .iter()
            .rev()
            .find(|line| !line.trim().is_empty());
        let modal = header.is_some_and(|line| modal_header(line.trim()));
        return (PLACEHOLDERS.contains(&body)
            && !modal
            && !action_banner_above(&lines, at)
            && !pane_has_codex_active_turn_in_pane(plain))
        .then(|| (at, body.to_string()));
    }
    let clipped = short_composer_footer(footer);
    if !clipped
        && !line_is_codex_footer_hint(footer)
        && !line_is_codex_fast_context_status(footer)
        && !line_is_codex_model_first_status(footer)
        && !line_is_codex_compact_status_line(footer)
    {
        return None;
    }
    let end = (0..last).rfind(|&at| !lines[at].trim().is_empty())?;
    let border = |line: &str, left: char, right: char| {
        line.trim()
            .strip_prefix(left)
            .and_then(|body| body.strip_suffix(right))
            .is_some_and(|body| {
                body.chars().count() + 2 >= COMPOSER_EDGE_MIN_GLYPHS
                    && body.chars().all(|ch| ch == '─')
            })
    };
    if border(lines[end], '╰', '╯') {
        let start = (0..end).rfind(|&at| border(lines[at], '╭', '╮'))?;
        let mut rows = Vec::new();
        let mut cursors = 0;
        for line in &lines[start + 1..end] {
            let body = line
                .trim_start()
                .strip_prefix("│ ")?
                .strip_suffix('│')?
                .trim_end();
            let body = if let Some(body) = body.strip_suffix('▌') {
                cursors += 1;
                body.strip_suffix(' ').unwrap_or(body)
            } else {
                body
            };
            if body.contains('▌') {
                return None;
            }
            rows.push(body);
        }
        return (cursors == 1).then(|| (start, rows.join("\n")));
    }
    let start = last_prompt(&lines[..=end])?;
    let rows = compact_rows(lines[start..=end].iter().copied(), CompactRows::Submission)?;
    if clipped
        && (action_banner_above(&lines, start) || rows.iter().all(|row| row.trim().is_empty()))
    {
        return None;
    }
    Some((start, rows.join("\n")))
}

fn dim_hint(pane: &str, at: usize, body: &str) -> bool {
    !body.is_empty()
        && !body.contains('\n')
        && pane.lines().nth(at).is_some_and(compact_body_is_fully_dim)
}

pub(super) fn recent_has_codex_compact_composer(recent: &[&str]) -> bool {
    compact_composer_prompt(recent).is_some()
}

pub(super) fn pane_has_codex_prompt_draft(pane: &str) -> bool {
    active_composer_visible_prompt_draft_in_pane(pane).is_some()
        || pane
            .lines()
            .rev()
            .map(|line| line.trim_end())
            .find(|line| !line.trim().is_empty())
            .and_then(codex_visible_prompt_draft_text)
            .is_some()
}

fn codex_visible_prompt_draft_text(line: &str) -> Option<&str> {
    let trimmed = line.trim_matches(blank);
    if let Some(rest) = trimmed.strip_prefix('›') {
        let text = rest.trim_matches(blank);
        return (!text.is_empty()).then_some(text);
    }
    codex_composer_body_draft_text(line)
}

fn codex_composer_body_draft_text(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if !(trimmed.starts_with('│') && trimmed.ends_with('│')) {
        return None;
    }
    let inner = trimmed.trim_matches('│').trim_matches(blank);
    let Some(cursor_index) = inner.rfind('▌') else {
        return None;
    };
    let before_cursor = inner[..cursor_index].trim_matches(blank);
    if before_cursor.is_empty() || codex_composer_placeholder_text(before_cursor) {
        None
    } else {
        Some(before_cursor)
    }
}

fn codex_composer_placeholder_text(text: &str) -> bool {
    [
        "send a message",
        "send a message...",
        "send a message…",
        "type / for commands",
        "type a message",
        "message",
    ]
    .contains(&text.trim().to_ascii_lowercase().as_str())
}

const EDIT_HINTS: &[&str] = &[
    "Ctrl+J newline",
    "Ctrl+J for newline",
    "ctrl+j newline",
    "send ⏎",
    "⏎ send",
    "↵ send",
];

fn editing_footer(line: &str) -> bool {
    EDIT_HINTS.iter().any(|hint| line.contains(hint))
}

fn line_is_codex_footer_hint(line: &str) -> bool {
    editing_footer(line) || line.contains("Esc to interrupt") || line.contains("esc to interrupt")
}

const COMPOSER_EDGE_MIN_GLYPHS: usize = 8;

fn line_is_codex_composer_edge(line: &str) -> bool {
    let trimmed = line.trim();
    let total = trimmed.chars().count();
    let box_glyphs = trimmed
        .chars()
        .filter(|ch| is_box_drawing_char(*ch))
        .count();
    box_glyphs >= COMPOSER_EDGE_MIN_GLYPHS && box_glyphs * 2 >= total
}

fn is_box_drawing_char(ch: char) -> bool {
    (0x2500..=0x257F).contains(&(ch as u32))
}

const STATUS_MARKERS: &[&str] = &["context left", "% left", "tab to queue message"];
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Composer {
    Empty,
    Text(String),
    Unread,
}

pub(in crate::services::codex_tui) fn current_body_is_dim(capture: &str, body: &str) -> bool {
    let raw: Vec<_> = capture.lines().collect();
    let plain: Vec<_> = raw
        .iter()
        .map(|line| strip_ansi_escape_sequences(line))
        .collect();
    let Some(start) = last_prompt(&plain) else {
        return false;
    };
    let end = start + body.split('\n').count();
    let Some(rows) = plain.get(start..end) else {
        return false;
    };
    let footer = composer_footer(plain[end..].iter().map(String::as_str).enumerate().rev())
        .map_or(end, |(at, _)| end + at + 1);
    if plain[end..footer]
        .iter()
        .filter(|line| !line.trim().is_empty())
        .count()
        > 1
    {
        return false;
    }
    let observed = compact_rows(rows.iter().map(String::as_str), CompactRows::Notice)
        .map(|rows| rows.join("\n"));
    let observed = observed.as_deref().unwrap_or_default();
    if observed != body {
        return false;
    }
    shown_dim(&raw[start..end].join("\n"), DimRead::Wrapped)
}

pub(in crate::services::codex_tui) fn append_composer(
    raw: &[&str],
    plain: &[String],
) -> (Composer, bool) {
    let blank = |at: usize| plain[at].trim().is_empty();
    let Some((status, footer)) =
        composer_footer(plain.iter().map(String::as_str).enumerate().rev())
    else {
        return (Composer::Unread, false);
    };
    if !STATUS_MARKERS.iter().any(|mark| footer.contains(mark)) {
        return (Composer::Unread, false);
    }
    let Some(last) = status.checked_sub(2).filter(|_| blank(status - 1)) else {
        return (Composer::Unread, false);
    };
    let Some(top) = last_prompt(&plain[..=last]) else {
        return (Composer::Unread, false);
    };
    if top == 0
        || !blank(top - 1)
        || last - top > MAX_COMPOSER_ROWS
        || plain[top + 1..last + 1]
            .iter()
            .any(|line| !line.starts_with("  ") || line.trim().is_empty())
    {
        return (Composer::Unread, false);
    }
    let mut above = top - 1;
    while above > 0 && image_row(&plain[above - 1]) {
        above -= 1;
    }
    let attachments = above < top - 1;
    let unshaped = above > 0 && !attachments && plain[above - 1].contains("[Image #");
    if (attachments && (above == 0 || !blank(above - 1))) || unshaped {
        return (Composer::Unread, false);
    }
    let Some(rows) = compact_rows(
        plain[top..=last].iter().map(String::as_str),
        CompactRows::Append,
    ) else {
        return (Composer::Unread, false);
    };
    let first = rows[0];
    if top == last
        && (first.is_empty()
            || (!first.trim().is_empty()
                && raw[top]
                    .split_once('›')
                    .is_some_and(|(_, body)| shown_dim(body, DimRead::Append))))
    {
        return (Composer::Empty, attachments);
    }
    (Composer::Text(rows.join("\n")), attachments)
}

fn image_row(row: &str) -> bool {
    let label = row
        .strip_prefix("  ")
        .map(|line| line.trim_end())
        .unwrap_or_default();
    let number = label
        .strip_prefix("[Image #")
        .and_then(|rest| rest.strip_suffix(']'));
    number.is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CompactRows {
    Submission,
    Notice,
    Append,
}

fn compact_rows<'a>(
    mut lines: impl Iterator<Item = &'a str>,
    mode: CompactRows,
) -> Option<Vec<&'a str>> {
    let first = lines.next()?;
    let head = if mode == CompactRows::Append {
        first.trim_start_matches('›')
    } else {
        first.strip_prefix('›')?
    };
    std::iter::once(Some(head.strip_prefix(' ').unwrap_or(head)))
        .chain(lines.map(|row| {
            row.strip_prefix("  ")
                .or_else(|| (mode != CompactRows::Submission || row.is_empty()).then_some(row))
        }))
        .collect()
}

fn captured_draft(pane: &str) -> Option<(usize, String)> {
    composer_draft(pane, &strip_ansi_escape_sequences(pane))
}

pub fn submission_draft_in_pane(pane: &str) -> Option<String> {
    captured_draft(pane).map(|(_, body)| body)
}

fn submission_composer_start(pane: &str) -> Option<usize> {
    captured_draft(pane).map(|(start, _)| start)
}

pub(crate) struct Submission {
    pub(crate) ready: bool,
    pub(crate) draft: bool,
    pub(crate) modal: bool,
    pub(crate) body: Option<String>,
}

pub(crate) fn submission(pane: &str, plain: &str) -> Submission {
    let parsed = composer_draft(pane, plain);
    let draft = parsed
        .as_ref()
        .is_some_and(|(at, body)| !body.is_empty() && !dim_hint(pane, *at, body));
    let empty = parsed.is_some() && !draft;
    let displayed = if pane == plain {
        parsed
    } else {
        captured_draft(plain)
    };
    let start = displayed.as_ref().map(|(at, _)| *at);
    let modal = guarded_modal(plain, start);
    let ready = empty && !modal && !guarded_busy(plain, start);
    Submission {
        ready,
        draft,
        modal,
        body: displayed.map(|(_, body)| body),
    }
}

pub fn submission_modal_in_pane(pane: &str) -> bool {
    guarded_modal(pane, submission_composer_start(pane))
}

pub(in crate::services::codex_tui) fn owned_modal(plain: &str) -> bool {
    submission_modal_in_pane(plain) || super::composer_status::owned_overlay(plain)
}

pub fn submission_busy_in_pane(pane: &str) -> bool {
    guarded_busy(pane, submission_composer_start(pane))
}

fn guarded_busy(pane: &str, composer: Option<usize>) -> bool {
    composer.is_some_and(|composer| {
        pane_has_codex_active_turn_in_pane(
            &pane.lines().take(composer).collect::<Vec<_>>().join("\n"),
        )
    })
}
