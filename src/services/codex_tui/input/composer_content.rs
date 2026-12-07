//! The Herdr turn's reading of Codex's compact composer, the only form current captures show,
//! and the boxed body finder the tmux draft reader keeps.

use super::{
    COMPOSER_EDGE_BOTTOM_WINDOW, COMPOSER_FOOTER_ADJACENCY_LINES, FOOTER_HINT_BOTTOM_WINDOW,
    composer_status::{compact_body_is_fully_dim, compact_composer_prompt},
    line_is_codex_composer_edge, line_is_codex_footer_hint,
};

/// The body lines of the bottom-most boxed composer, bottom first; `None` unless its edges sit
/// right above the footer hint.
pub(super) fn boxed_composer_body<'r, 'a>(recent: &'r [&'a str]) -> Option<&'r [&'a str]> {
    let footer_idx = recent
        .iter()
        .take(FOOTER_HINT_BOTTOM_WINDOW)
        .position(|line| line_is_codex_footer_hint(line))?;
    let bottom_edge_idx = recent
        .iter()
        .take(COMPOSER_EDGE_BOTTOM_WINDOW)
        .position(|line| line_is_codex_composer_edge(line))?;
    if footer_idx > bottom_edge_idx
        || bottom_edge_idx - footer_idx > COMPOSER_FOOTER_ADJACENCY_LINES
    {
        return None;
    }
    let body_start = bottom_edge_idx + 1;
    let top_edge_offset = recent
        .iter()
        .skip(body_start)
        .position(|line| line_is_codex_composer_edge(line))?;
    Some(&recent[body_start..body_start + top_edge_offset])
}

/// What the active composer holds. Only `Empty` shows that a write lands on nothing a person typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerContent {
    Empty,
    Draft,
    /// Not one compact composer this reader can prove whole, such as any boxed screen.
    Unread,
}

/// Reads the compact composer anchored by the current footer at the bottom of a Herdr capture.
pub fn active_composer_content_in_pane(pane: &str) -> ComposerContent {
    let plain = super::strip_ansi_escape_sequences(pane);
    if super::pane_has_codex_active_turn_in_pane(&plain)
        || super::pane_has_codex_interactive_modal_in_pane(&plain)
    {
        return ComposerContent::Unread;
    }
    let lines: Vec<&str> = plain.lines().map(str::trim_end).collect();
    let shown: Vec<usize> = (0..lines.len())
        .rev()
        .filter(|&i| !lines[i].trim_matches(blank).is_empty())
        .take(3)
        .collect();
    let rows: Vec<&str> = shown.iter().map(|&i| lines[i]).collect();
    let Some(prompt) = compact_composer_prompt(&rows) else {
        return ComposerContent::Unread;
    };
    let prompt_at = shown[prompt];
    let blank_above = prompt_at
        .checked_sub(1)
        .is_none_or(|above| lines[above].trim_matches(blank).is_empty());
    let Some(input) = rows[prompt].strip_prefix('›') else {
        return ComposerContent::Unread;
    };
    if !blank_above {
        return ComposerContent::Unread;
    }
    if input.trim_matches(blank).is_empty()
        || pane
            .lines()
            .nth(prompt_at)
            .is_some_and(compact_body_is_fully_dim)
    {
        ComposerContent::Empty
    } else {
        ComposerContent::Draft
    }
}

fn blank(ch: char) -> bool {
    ch.is_whitespace() || ch == '\u{00a0}'
}
