use super::CancelToken;
use super::cancel_token_claude_interrupt::{
    HostedInterruptState, HostedSubmission, HostedTurnStart, OwnStart,
    hosted_stop_settlement_available,
};
use crate::services::claude_tui::host_input::{InputRun as HostRun, StopCause};
use std::sync::atomic::Ordering;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputPhase {
    BeforeInput,
    Attempting,
    FinishedNoAttempt,
    FinishedUntouched,
    MayHaveWritten,
    Closed,
}

pub struct HostedInputState {
    pub submission: HostedSubmission,
    pub(crate) phase: InputPhase,
    pub execution: Option<String>,
}

#[cfg(any(test, feature = "test-support"))]
impl HostedInputState {
    pub fn phase(&self) -> InputPhase {
        self.phase
    }
}

impl Default for HostedInputState {
    fn default() -> Self {
        Self {
            submission: HostedSubmission::Unsubmitted,
            phase: InputPhase::BeforeInput,
            execution: None,
        }
    }
}

pub enum InputRun<T> {
    Ran(T),
    Closed,
}

impl HostedInterruptState {
    pub(crate) fn close_before_start(&self, input: &mut HostedInputState) -> bool {
        if !hosted_stop_settlement_available() {
            return false;
        }
        if input.phase == InputPhase::Closed {
            return input.submission == HostedSubmission::Unsubmitted;
        }
        if !self.user_stop.load(Ordering::Acquire)
            || input.submission != HostedSubmission::Unsubmitted
            || !matches!(
                input.phase,
                InputPhase::BeforeInput
                    | InputPhase::FinishedNoAttempt
                    | InputPhase::FinishedUntouched
            )
        {
            return false;
        }
        let mut own = self.own_start.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *own {
            OwnStart::Unseen(callback) => {
                callback.take();
            }
            OwnStart::Seen { .. } => return false,
        }
        input.phase = InputPhase::Closed;
        true
    }

    pub fn prepare_input(&self, input: &mut HostedInputState) -> bool {
        if self.close_before_start(input) {
            return false;
        }
        if input.phase == InputPhase::Closed {
            return false;
        }
        input.phase = InputPhase::Attempting;
        true
    }

    pub fn finish_input(
        &self,
        input: &mut HostedInputState,
        submission: HostedSubmission,
        untouched: bool,
    ) {
        input.submission = submission;
        input.phase = if untouched {
            InputPhase::FinishedUntouched
        } else {
            InputPhase::MayHaveWritten
        };
    }
}

pub fn finish_execution(token: Option<&CancelToken>) {
    if !hosted_stop_settlement_available() {
        return;
    }
    let Some(state) = token.and_then(CancelToken::hosted_interrupt_state) else {
        return;
    };
    let mut input = state.submission.lock().unwrap_or_else(|e| e.into_inner());
    if input.phase == InputPhase::BeforeInput {
        input.phase = InputPhase::FinishedNoAttempt;
    }
    state.close_before_start(&mut input);
}

#[cfg(unix)]
pub(crate) fn observed_execution(
    provider: crate::domain::provider::ProviderKind,
    owner: &crate::db::dispatched_sessions::hosted_execution::HostedOwner,
    cancel: Option<&CancelToken>,
    cancelled: &str,
    run: impl FnOnce() -> Result<(), String>,
    settle: impl FnOnce(bool),
) -> Result<(), String> {
    let launching = crate::services::hosted_launch::clear_epoch::Launching::enter(owner)?;
    if hosted_stop_settlement_available()
        && let Some(token) = cancel
        && token
            .try_prepare_hosted_interrupt(provider, owner)
            .is_none()
    {
        return Err(match token.cancelled.load(Ordering::Acquire) {
            true => cancelled.to_string(),
            false => "hosted turn: the token holds another turn's stop state".to_string(),
        });
    }
    if prelaunch_closed(cancel)? {
        return Ok(());
    }
    let result = run();
    finish_execution(cancel);
    drop(launching);
    settle(result.is_ok());
    result
}

pub fn prelaunch_closed(token: Option<&CancelToken>) -> Result<bool, String> {
    if !hosted_stop_settlement_available() {
        return Ok(false);
    }
    let Some(state) = token.and_then(CancelToken::hosted_interrupt_state) else {
        return Ok(false);
    };
    let mut input = state
        .submission
        .try_lock()
        .map_err(|_| "hosted turn: input observation busy; turn stays held".to_owned())?;
    Ok(state.close_before_start(&mut input))
}

#[cfg(unix)]
fn ended_untouched_locked(input: &HostedInputState) -> bool {
    input.submission == HostedSubmission::Unsubmitted
        && matches!(
            input.phase,
            InputPhase::FinishedNoAttempt | InputPhase::FinishedUntouched
        )
}

#[cfg(unix)]
pub fn awaits_unsent_rewind(token: &CancelToken) -> bool {
    token.is_completion_cleanup()
        || token.hosted_interrupt_state().is_some_and(|state| {
            let input = state.submission.lock().unwrap_or_else(|e| e.into_inner());
            input.phase == InputPhase::BeforeInput || ended_untouched_locked(&input)
        })
}

#[cfg(all(unix, any(test, feature = "test-support")))]
pub fn ended_untouched(token: &CancelToken) -> bool {
    token.hosted_interrupt_state().is_some_and(|state| {
        ended_untouched_locked(&state.submission.lock().unwrap_or_else(|e| e.into_inner()))
    })
}

#[cfg(unix)]
pub fn ended_untouched_without_stop(token: &CancelToken) -> bool {
    let Some(state) = token.hosted_interrupt_state() else {
        return token.is_completion_cleanup() && !token.native_stop.first_key().may_have_written();
    };
    let input = state.submission.lock().unwrap_or_else(|e| e.into_inner());
    ended_untouched_locked(&input) && !state.user_stop.load(Ordering::Acquire)
}

fn observed_input<T>(
    cancel: Option<&CancelToken>,
    nonce: Option<&str>,
    start: impl FnOnce() -> Option<HostedTurnStart>,
    closed: impl FnOnce(),
    write: impl FnOnce() -> T,
    observe: impl FnOnce(&T) -> (HostedSubmission, bool),
) -> Result<InputRun<T>, String> {
    let state = cancel
        .filter(|_| hosted_stop_settlement_available())
        .and_then(CancelToken::hosted_interrupt_state);
    let Some(state) = state else {
        return Ok(InputRun::Ran(write()));
    };
    let mut input = state.submission.lock().unwrap_or_else(|e| e.into_inner());
    if !state.prepare_input(&mut input) {
        closed();
        return Ok(InputRun::Closed);
    }
    if let Some(nonce) = nonce {
        input.execution = Some(nonce.to_owned());
    }
    if let Some(start) = start() {
        if nonce.is_none() {
            input.execution = Some(start.execution_nonce.clone());
        }
        if !state.record_turn_start(start) {
            return Err("hosted turn: the token already began another turn".into());
        }
    }
    let run = write();
    let (submission, untouched) = observe(&run);
    state.finish_input(&mut input, submission, untouched);
    Ok(InputRun::Ran(run))
}
pub fn claude_observed_input(
    cancel: Option<&CancelToken>,
    start: impl FnOnce() -> HostedTurnStart,
    write: impl FnOnce() -> HostRun,
) -> Result<InputRun<HostRun>, String> {
    observed_input(
        cancel,
        None,
        || Some(start()),
        || {
            crate::services::claude_tui::owner_input::hosted_input_closed();
        },
        write,
        |run| {
            let submission = match run {
                HostRun::Applied => HostedSubmission::Submitted,
                HostRun::Indeterminate {
                    confirmed: 1,
                    cause: StopCause::Send(_),
                } => HostedSubmission::Unknown,
                _ => HostedSubmission::Unsubmitted,
            };
            (
                submission,
                matches!(
                    run,
                    HostRun::Refused(_) | HostRun::Cancelled { confirmed: 0 }
                ),
            )
        },
    )
}
#[cfg(unix)]
pub(crate) fn codex_observed_input(
    cancel: Option<&CancelToken>,
    nonce: &str,
    start: impl FnOnce() -> Option<HostedTurnStart>,
    write: impl FnOnce() -> crate::services::claude_tui::host_input::PlanRun,
) -> Result<InputRun<crate::services::claude_tui::host_input::PlanRun>, String> {
    observed_input(
        cancel,
        Some(nonce),
        start,
        || {},
        write,
        |run| {
            let submission = match &run.run {
                HostRun::Applied => HostedSubmission::Submitted,
                HostRun::Indeterminate { .. } if run.enter_attempted => HostedSubmission::Unknown,
                _ => HostedSubmission::Unsubmitted,
            };
            (submission, run.composer_untouched())
        },
    )
}
