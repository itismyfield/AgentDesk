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
pub(crate) fn followup_prompt_ready_timeout() -> Duration {
    crate::config_live_reload::current()
        .and_then(|cfg| cfg.runtime.followup_prompt_ready_timeout_secs)
        .filter(|secs| *secs > 0)
        .map(|secs| Duration::from_secs(secs.min(86_400)))
        .unwrap_or(FOLLOWUP_PROMPT_READY_TIMEOUT)
}

