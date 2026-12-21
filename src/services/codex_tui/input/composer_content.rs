use super::composer_status::{
    Footer, composer_footer, last_prompt, line_is_codex_compact_prompt_marker, recent,
};
use super::modal::ModalJudge;
use crate::services::tui_input::ansi::strip_ansi_escape_sequences;

pub(crate) struct Composer<'a> {
    rows: Vec<&'a str>,
}

impl<'a> Composer<'a> {
    pub(crate) fn parse(plain: &'a str) -> Self {
        Self {
            rows: plain.lines().collect(),
        }
    }

    pub(super) fn modal(&self) -> ModalJudge<'_, 'a> {
        ModalJudge::new(&self.rows)
    }

    fn start(&self) -> Option<usize> {
        let lines = &self.rows;
        let (last, footer) = composer_footer(lines.iter().copied().enumerate().rev())?;
        let end = (0..last).rfind(|&at| !lines[at].trim().is_empty())?;
        if lines[end].trim_start().starts_with('╰') {
            if !editing_footer(footer) {
                return None;
            }
            return (0..end).rfind(|&at| lines[at].trim_start().starts_with('╭'));
        }
        let prompt = last_prompt(&lines[..=end])?;
        let footer = Footer::read(footer)?;
        if !line_is_codex_compact_prompt_marker(lines[prompt]) {
            return None;
        }
        let (top, body_end) = prompt
            .checked_sub(1)
            .filter(|&at| lines[at] == lines[end] && edge(lines[end]))
            .map_or((prompt, end + 1), |at| (at, end));
        (lines
            .get(prompt + 1..body_end)?
            .iter()
            .all(|line| line.trim().is_empty() || line.starts_with("  "))
            && !(footer == Footer::Short && self.modal().action_banner_above(top)))
        .then_some(top)
    }

    pub(super) fn active_marker(&self) -> Option<&'a str> {
        active(&self.rows)
    }

    fn outside_active(&self, start: Option<usize>) -> bool {
        active(&self.rows[..start.unwrap_or(self.rows.len())]).is_some()
    }

    pub(super) fn submission_state(&self) -> Submission {
        let start = self.start();
        let modal = self.modal().guarded(start);
        Submission {
            ready: start.is_some() && !modal && !self.outside_active(start),
            modal,
        }
    }

    pub(super) fn prompt_ready(&self) -> bool {
        let tail: Vec<_> = recent(&self.rows).take(6).collect();
        let footer = tail
            .iter()
            .take(5)
            .position(|line| editing_footer(line) || interrupt_hint(line));
        let border = tail.iter().position(|line| edge(line));
        !tail.is_empty()
            && !tail.iter().any(|line| active_row(line))
            && !self.modal().ready_header()
            && (border
                .zip(footer)
                .is_some_and(|(edge, footer)| (footer..=footer + 3).contains(&edge))
                || self.submission_state().ready)
    }

    pub(in crate::services::codex_tui) fn owned_modal(&self) -> bool {
        self.modal().guarded(self.start()) || self.modal().owned_overlay(true)
    }

    #[cfg(unix)]
    pub(super) fn compact_ready(&self, entered: bool) -> bool {
        let modal = self.modal();
        !modal.owned_overlay(!entered)
            && !modal.ready_header()
            && self.submission_state().ready
            && !modal.dismissible_banner()
    }
}

fn interrupt_hint(line: &str) -> bool {
    line.contains("esc to interrupt") || line.contains("Esc to interrupt")
}

fn active_row(line: &str) -> bool {
    line.starts_with(['•', '◦']) && interrupt_hint(line)
}

fn active<'a>(rows: &[&'a str]) -> Option<&'a str> {
    recent(rows).take(6).find(|line| active_row(line))
}

fn editing_footer(line: &str) -> bool {
    [
        "Ctrl+J newline",
        "Ctrl+J for newline",
        "ctrl+j newline",
        "send ⏎",
        "⏎ send",
        "↵ send",
    ]
    .iter()
    .any(|hint| line.contains(hint))
}

fn edge(line: &str) -> bool {
    let line = line.trim();
    let box_glyphs = line
        .chars()
        .filter(|&ch| ('\u{2500}'..='\u{257f}').contains(&ch))
        .count();
    box_glyphs >= 8 && box_glyphs * 2 >= line.chars().count()
}

pub struct BoxedComposerEvidence {
    pub boxed: bool,
    pub active: bool,
    pub modal: bool,
    pub ready: bool,
}

pub fn boxed_composer_evidence(capture: &str) -> BoxedComposerEvidence {
    let plain = strip_ansi_escape_sequences(capture);
    let pane = Composer::parse(&plain);
    let mut tail = pane
        .rows
        .iter()
        .rev()
        .map(|row| row.trim())
        .filter(|row| !row.is_empty());
    let boxed = matches!((tail.next(), tail.next(), tail.next(), tail.next()),
        (Some(_), Some(bottom), Some(body), Some(top))
        if bottom.starts_with('╰') && bottom.ends_with('╯') && body.starts_with('│') && body.ends_with('│')
            && top.starts_with('╭') && top.ends_with('╮'));
    let start = pane.start();
    let active = active(&pane.rows).is_some() || pane.outside_active(start);
    let judge = pane.modal();
    let modal = judge.guarded(start) || judge.ready_header() || judge.owned_overlay(true);
    BoxedComposerEvidence {
        boxed,
        active,
        modal,
        ready: start.is_some() && !active && !modal,
    }
}

pub(crate) struct Submission {
    pub(crate) ready: bool,
    pub(crate) modal: bool,
}

pub(crate) fn submission(plain: &str) -> Submission {
    Composer::parse(plain).submission_state()
}

pub fn submission_modal_in_pane(plain: &str) -> bool {
    let pane = Composer::parse(plain);
    pane.modal().guarded(pane.start())
}

pub fn submission_busy_in_pane(plain: &str) -> bool {
    let pane = Composer::parse(plain);
    pane.outside_active(pane.start())
}
