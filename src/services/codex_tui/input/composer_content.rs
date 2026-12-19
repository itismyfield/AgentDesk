use super::composer_status::{
    SCAN_ROWS, action_banner_above, composer_footer, default_context_footer, guarded_modal,
    last_prompt, line_is_codex_compact_prompt_marker, line_is_codex_compact_status_line,
    line_is_codex_fast_context_status, line_is_codex_model_first_status,
    pane_has_interactive_modal, recent, short_composer_footer,
};
use crate::services::tui_input::ansi::strip_ansi_escape_sequences;

const ACTIVE_TURN_ROWS: usize = 6;
const COMPOSER_EDGE_BOTTOM_WINDOW: usize = 6;
const FOOTER_HINT_BOTTOM_WINDOW: usize = 5;
const COMPOSER_FOOTER_ADJACENCY_LINES: usize = 3;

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

pub(super) fn composer_ready(pane: &str) -> bool {
    let rows = recent(pane, SCAN_ROWS, |line| line.trim_end());
    !rows.is_empty()
        && active_turn_marker(&rows).is_none()
        && !pane_has_interactive_modal(pane)
        && (compact_composer_prompt(&rows).is_some() || anchors(&rows).is_some())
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

pub struct BoxedComposerEvidence {
    pub boxed: bool,
    pub active: bool,
    pub modal: bool,
    pub ready: bool,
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
    let active = pane_has_codex_active_turn_in_pane(&plain) || submission_busy_in_pane(&plain);
    let state = submission(&plain);
    let modal = state.modal
        || pane_has_interactive_modal(&plain)
        || super::composer_status::owned_overlay(&plain);
    BoxedComposerEvidence {
        boxed,
        active,
        modal,
        ready: state.ready && !active && !modal,
    }
}

fn compact_composer_prompt(recent: &[&str]) -> Option<usize> {
    let (status, footer) = composer_footer(recent.iter().copied().enumerate())?;
    let prompt = recent.get(status + 1)?;
    (line_is_codex_compact_prompt_marker(prompt)
        && (line_is_codex_compact_status_line(footer)
            || line_is_codex_fast_context_status(footer)
            || short_composer_footer(footer)
            || default_context_footer(footer).is_some()))
    .then_some(status + 1)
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

fn submission_composer_start(pane: &str) -> Option<usize> {
    let lines: Vec<_> = pane.lines().collect();
    let (last, footer) = composer_footer(lines.iter().copied().enumerate().rev())?;
    if !(short_composer_footer(footer)
        || line_is_codex_footer_hint(footer)
        || line_is_codex_fast_context_status(footer)
        || line_is_codex_model_first_status(footer)
        || line_is_codex_compact_status_line(footer)
        || default_context_footer(footer).is_some())
    {
        return None;
    }
    let end = (0..last).rfind(|&at| !lines[at].trim().is_empty())?;
    if lines[end].trim_start().starts_with('╰') {
        if !editing_footer(footer) {
            return None;
        }
        return (0..end).rfind(|&at| lines[at].trim_start().starts_with('╭'));
    }
    let start = last_prompt(&lines[..=end])?;
    (!action_banner_above(&lines, start)).then_some(start)
}

pub(crate) struct Submission {
    pub(crate) ready: bool,
    pub(crate) modal: bool,
}

pub(crate) fn submission(plain: &str) -> Submission {
    let start = submission_composer_start(plain);
    let modal = guarded_modal(plain, start);
    let ready = start.is_some() && !modal && !guarded_busy(plain, start);
    Submission { ready, modal }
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
