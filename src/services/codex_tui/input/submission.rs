use super::*;

/// The text `plan` types, without its keys.
pub(crate) fn plan_text(plan: &[TuiInputAction]) -> String {
    plan.iter()
        .filter_map(|action| match action {
            TuiInputAction::Literal(text) | TuiInputAction::PasteBuffer(text) => {
                Some(text.as_str())
            }
            TuiInputAction::Enter
            | TuiInputAction::Escape
            | TuiInputAction::CtrlU
            | TuiInputAction::Backspace(_)
            | TuiInputAction::Left
            | TuiInputAction::Right => None,
        })
        .collect()
}

pub fn owned_prompt_frame(prompt: &str) -> Result<String, String> {
    Ok(plan_text(&plan_prompt_submit(prompt)?))
}

pub fn owned_prompt_plan(prompt: &str) -> Result<Vec<TuiInputAction>, String> {
    Ok(vec![
        TuiInputAction::PasteBuffer(owned_prompt_frame(prompt)?),
        TuiInputAction::Enter,
    ])
}
