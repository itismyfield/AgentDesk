#[cfg(unix)]
use super::input::TuiInputAction;
pub(crate) use crate::services::claude_tui::host_input::LegacyInput::Codex as LEGACY_INPUT;
pub(crate) use crate::services::claude_tui::host_input::{InputRefusal, InputRun, PlanRun};
#[cfg(unix)]
use crate::services::claude_tui::host_input::{Protocol, writer};
#[cfg(unix)]
use crate::services::provider::CancelToken;
#[cfg(unix)]
use crate::services::session_host::{AuthorizedHostTarget, HerdrTarget};

/// A plan on a Herdr pane: its own gate admits each write, and only a confirmed write succeeds.
#[cfg(unix)]
pub(crate) fn run_herdr(
    target: &HerdrTarget,
    actions: &[TuiInputAction],
    cancel_token: Option<&CancelToken>,
) -> PlanRun {
    let mut actions = actions.to_vec();
    if let [
        ..,
        TuiInputAction::Literal(text) | TuiInputAction::PasteBuffer(text),
        TuiInputAction::Enter,
    ] = actions.as_mut_slice()
        && leaves_completion_open(text)
    {
        text.push(' ');
    }
    writer(
        target.pane_id(),
        target,
        AuthorizedHostTarget::herdr(target),
        cancel_token,
        Protocol::Codex,
    )
    .run(&actions, |_, _, _| Ok(()))
}

#[cfg(unix)]
fn leaves_completion_open(text: &str) -> bool {
    text.split_whitespace()
        .next_back()
        .is_some_and(|word| word.starts_with(['@', '$']))
}
