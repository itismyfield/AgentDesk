#[cfg(unix)]
use super::input::PROMPT_READY_CANCELLED_ERROR;
#[cfg(unix)]
use super::input::TuiInputAction;
pub(crate) use crate::services::claude_tui::host_input::{
    InputRefusal, InputRun, PlanRun, StopCause,
};
#[cfg(unix)]
use crate::services::claude_tui::host_input::{PlanAction, Protocol, Step, writer};
#[cfg(unix)]
use crate::services::provider::CancelToken;
#[cfg(unix)]
use crate::services::session_host::HostKey;
#[cfg(unix)]
use crate::services::session_host::{AuthorizedHostTarget, HerdrTarget};

#[cfg(unix)]
impl PlanAction for TuiInputAction {
    fn step(&self) -> Step<'_> {
        match self {
            Self::Literal(text) => Step::Literal(text),
            Self::PasteBuffer(text) => Step::Paste(text),
            Self::Enter => Step::Key(HostKey::Enter),
            Self::Escape => Step::Key(HostKey::Escape),
        }
    }
}

/// A plan on a Herdr pane: its own gate admits each write, and only a confirmed write succeeds.
#[cfg(unix)]
pub(crate) fn run_herdr(
    target: &HerdrTarget,
    actions: &[TuiInputAction],
    cancel_token: Option<&CancelToken>,
) -> PlanRun {
    writer(
        target.pane_id(),
        target,
        AuthorizedHostTarget::herdr(target),
        cancel_token,
        Protocol::Codex,
    )
    .run(actions, |_, _, _| Ok(()))
}

#[cfg(unix)]
pub(crate) fn run_guarded_herdr(
    target: &HerdrTarget,
    actions: &[TuiInputAction],
    cancel: Option<&CancelToken>,
) -> PlanRun {
    use super::input::{composer_content::Composer, strip_ansi_escape_sequences};
    use crate::services::claude_tui::host_input::PROMPT_INPUT_BEFORE_ENTER_SETTLE;
    use crate::services::provider::cancel_requested;
    use crate::services::tui_input::submission::Refusal;

    if cancel_requested(cancel) {
        return PlanRun::untouched(InputRun::Cancelled { confirmed: 0 });
    }
    let capture = || {
        let screen = target
            .capture_ansi(-80)
            .ok_or(Refusal::CaptureUnavailable)?;
        Composer::parse(&strip_ansi_escape_sequences(&screen))
            .guarded_submit_shape()
            .ok_or(Refusal::NotReady)
    };
    let (width, banner) = match capture() {
        Ok(shape) => shape,
        Err(reason) => {
            return PlanRun::untouched(InputRun::Refused(InputRefusal::Composer(reason)));
        }
    };
    let check = |action: &TuiInputAction, next: Option<&TuiInputAction>, confirmed| {
        if !matches!(action, TuiInputAction::Escape) && !matches!(next, Some(TuiInputAction::Enter))
        {
            return Ok(());
        }
        std::thread::sleep(PROMPT_INPUT_BEFORE_ENTER_SETTLE);
        if cancel_requested(cancel) {
            return Err(InputRun::Cancelled { confirmed });
        }
        let verdict = capture().and_then(|(after, banner)| {
            if banner {
                Err(Refusal::NotReady)
            } else if after != width {
                Err(Refusal::GeometryChanged)
            } else {
                Ok(())
            }
        });
        verdict.map_err(|reason| {
            if matches!(action, TuiInputAction::Escape) {
                InputRun::Refused(InputRefusal::Composer(reason))
            } else {
                InputRun::Indeterminate {
                    confirmed,
                    cause: StopCause::Refused(InputRefusal::Composer(reason)),
                }
            }
        })
    };
    let guarded = writer(
        target.pane_id(),
        target,
        AuthorizedHostTarget::herdr(target),
        cancel,
        Protocol::GuardedCodex,
    );
    if banner {
        let actions = std::iter::once(TuiInputAction::Escape)
            .chain(actions.iter().cloned())
            .collect::<Vec<_>>();
        guarded.run(&actions, check)
    } else {
        guarded.run(actions, check)
    }
}

#[cfg(unix)]
fn refusal_error(run: &InputRun) -> String {
    match run {
        InputRun::Indeterminate { .. } => format!("codex tui input held after mutation: {run:?}"),
        _ => format!("codex tui input refused before mutation: {run:?}"),
    }
}

#[cfg(unix)]
pub(crate) fn legacy_result(run: InputRun) -> Result<(), String> {
    match run {
        InputRun::Applied => Ok(()),
        InputRun::Cancelled { .. } => Err(PROMPT_READY_CANCELLED_ERROR.to_string()),
        InputRun::Indeterminate {
            cause: StopCause::Send(error),
            ..
        } => Err(error),
        stopped => Err(refusal_error(&stopped)),
    }
}
