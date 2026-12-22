use super::literal_chunks::split_literal_chunks;
pub(crate) const DEFAULT_LITERAL_CHUNK_CHARS: usize = 1800;
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TuiInputAction {
    Literal(String),
    PasteBuffer(String),
    Enter,
    Escape,
    CtrlU,
    Backspace(usize),
    Left,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptReadinessSnapshot {
    pub prompt_marker_detected: bool,
    pub tmux_pane_alive: bool,
    pub capture_available: bool,
    pub pane_tail: String,
}

impl PromptReadinessSnapshot {
    pub(crate) fn from_capture(
        pane: Option<&str>,
        tmux_pane_alive: bool,
        read: impl FnOnce(&str) -> (bool, String),
    ) -> Self {
        let (prompt_marker_detected, pane_tail) = pane
            .map(read)
            .unwrap_or_else(|| (false, "<capture unavailable>".into()));
        Self {
            prompt_marker_detected,
            tmux_pane_alive,
            capture_available: pane.is_some(),
            pane_tail,
        }
    }

    pub(crate) fn live_capture(&self) -> bool {
        self.tmux_pane_alive && self.capture_available
    }

    pub(crate) fn live_marker(&self) -> bool {
        self.live_capture() && self.prompt_marker_detected
    }
}

pub fn plan_prompt_submit(prompt: &str) -> Result<Vec<TuiInputAction>, String> {
    validate_prompt_text(prompt)?;
    validate_prompt_not_empty(prompt)?;
    let mut actions = if prompt.contains(['\n', '\r']) {
        vec![TuiInputAction::PasteBuffer(prompt.to_string())]
    } else {
        split_literal_chunks(prompt, DEFAULT_LITERAL_CHUNK_CHARS)
            .into_iter()
            .map(TuiInputAction::Literal)
            .collect::<Vec<_>>()
    };
    actions.push(TuiInputAction::Enter);
    Ok(actions)
}

pub(crate) fn debug_tail(pane: &str, count: usize) -> String {
    let mut lines = pane
        .lines()
        .rev()
        .take(count)
        .map(|line| line.trim_end_matches('\r'))
        .collect::<Vec<_>>();
    lines.reverse();
    lines.join("\n").trim().to_string()
}

pub(crate) fn validate_prompt_text(input: &str) -> Result<(), String> {
    if input
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return Err("prompt contains unsupported terminal control characters".to_string());
    }
    Ok(())
}

fn validate_prompt_not_empty(input: &str) -> Result<(), String> {
    if input.trim().is_empty() {
        return Err("prompt must contain non-whitespace text".to_string());
    }
    Ok(())
}

use std::time::Duration;
pub const FOLLOWUP_PROMPT_READY_TIMEOUT: Duration = Duration::from_secs(45);
