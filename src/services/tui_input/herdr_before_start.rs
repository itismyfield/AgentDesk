use crate::services::{
    claude_tui::host_input::{InputRun, StopCause},
    provider::{
        CancelToken,
        cancel_token_claude_interrupt::{
            HerdrSubmission, HerdrTurnStart, herdr_stop_settlement_available,
        },
        herdr_before_start::InputRun as Observed,
    },
    tui_o::exact_submission,
};
fn observed_input<T>(
    cancel: Option<&CancelToken>,
    nonce: Option<&str>,
    start: impl FnOnce() -> Option<HerdrTurnStart>,
    closed: impl FnOnce(),
    write: impl FnOnce() -> T,
    observe: impl FnOnce(&T) -> (HerdrSubmission, bool),
) -> Result<Observed<T>, String> {
    let state = cancel
        .filter(|_| herdr_stop_settlement_available() || exact_submission::logical_key().is_some())
        .and_then(CancelToken::herdr_interrupt_state);
    let Some(state) = state else {
        exact_submission::begin_input()?;
        return Ok(Observed::Ran(write()));
    };
    let mut input = state.submission.lock().unwrap_or_else(|e| e.into_inner());
    if !state.prepare_input(&mut input) {
        closed();
        return Ok(Observed::Closed);
    }
    if let Some(nonce) = nonce {
        input.execution = Some(nonce.to_owned());
    }
    exact_submission::begin_input()?;
    if let Some(start) = start() {
        if nonce.is_none() {
            input.execution = Some(start.execution_nonce.clone());
        }
        if !state.record_turn_start(start) {
            return Err("herdr turn: the token already began another turn".into());
        }
    }
    let run = write();
    let (submission, untouched) = observe(&run);
    state.finish_input(&mut input, submission, untouched);
    Ok(Observed::Ran(run))
}
pub fn claude_observed_input(
    cancel: Option<&CancelToken>,
    start: impl FnOnce() -> HerdrTurnStart,
    write: impl FnOnce() -> InputRun,
) -> Result<Observed<InputRun>, String> {
    observed_input(
        cancel,
        None,
        || Some(start()),
        || {
            crate::services::claude_tui::owner_input::herdr_input_closed();
        },
        write,
        |run| {
            let submission = match run {
                InputRun::Applied => HerdrSubmission::Submitted,
                InputRun::Indeterminate {
                    confirmed: 1,
                    cause: StopCause::Send(_),
                } => HerdrSubmission::Unknown,
                _ => HerdrSubmission::Unsubmitted,
            };
            (
                submission,
                matches!(
                    run,
                    InputRun::Refused(_) | InputRun::Cancelled { confirmed: 0 }
                ),
            )
        },
    )
}
#[cfg(unix)]
use crate::services::claude_tui::host_input::PlanRun;
#[cfg(unix)]
pub(crate) fn codex_observed_input(
    cancel: Option<&CancelToken>,
    nonce: &str,
    start: impl FnOnce() -> Option<HerdrTurnStart>,
    write: impl FnOnce() -> PlanRun,
) -> Result<Observed<PlanRun>, String> {
    observed_input(
        cancel,
        Some(nonce),
        start,
        || {},
        || {
            let run = write();
            exact_submission::observe_untouched(run.composer_untouched());
            run
        },
        |run| {
            let submission = match &run.run {
                InputRun::Applied => HerdrSubmission::Submitted,
                InputRun::Indeterminate { .. } if run.enter_attempted => HerdrSubmission::Unknown,
                _ => HerdrSubmission::Unsubmitted,
            };
            (submission, run.composer_untouched())
        },
    )
}
