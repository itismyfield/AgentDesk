//! Complete current-composer evidence used by guarded prompt submission.

use super::*;

pub fn owned_prompt_frame(prompt: &str) -> Result<String, String> {
    Ok(plan_prompt_submit(prompt)?
        .into_iter()
        .filter_map(|action| match action {
            TuiInputAction::Literal(text) | TuiInputAction::PasteBuffer(text) => Some(text),
            TuiInputAction::Enter
            | TuiInputAction::Escape
            | TuiInputAction::CtrlU
            | TuiInputAction::Backspace(_)
            | TuiInputAction::Left
            | TuiInputAction::Right => None,
        })
        .collect())
}

pub fn owned_prompt_plan(prompt: &str) -> Result<Vec<TuiInputAction>, String> {
    Ok(vec![
        TuiInputAction::PasteBuffer(owned_prompt_frame(prompt)?),
        TuiInputAction::Enter,
    ])
}

fn read(raw: &str, judge: impl FnOnce(&Composer<'_>) -> bool) -> (bool, String) {
    let plain = strip_ansi_escape_sequences(raw);
    (
        judge(&Composer::parse(&plain)),
        prompt_ready_debug_tail(&plain),
    )
}

pub fn submission_readiness_from_ansi_pane(pane: &str) -> (bool, String) {
    read(pane, |screen| screen.submission_state().ready)
}
