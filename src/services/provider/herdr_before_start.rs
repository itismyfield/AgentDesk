//! Input lifetime evidence, separate from the provider's submission observation.
use super::CancelToken;
use super::cancel_token_claude_interrupt::{
    HerdrInterruptState, HerdrSubmission, HerdrTurnStart, OwnStart, herdr_stop_settlement_available,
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

pub struct HerdrInputState {
    pub submission: HerdrSubmission,
    #[cfg(any(test, feature = "test-support"))]
    pub phase: InputPhase,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) phase: InputPhase,
    /// The execution nonce this input went to, recorded under this lock before any write.
    pub execution: Option<String>,
}

impl Default for HerdrInputState {
    fn default() -> Self {
        Self {
            submission: HerdrSubmission::Unsubmitted,
            phase: InputPhase::BeforeInput,
            execution: None,
        }
    }
}

/// A Closed result never invokes the host input runner.
pub enum InputRun<T> {
    Ran(T),
    Closed,
}

impl HerdrInterruptState {
    /// Caller holds the input lock. Own-start is only negative evidence.
    pub(crate) fn close_before_start(&self, input: &mut HerdrInputState) -> bool {
        if !herdr_stop_settlement_available() {
            return false;
        }
        if input.phase == InputPhase::Closed {
            return input.submission == HerdrSubmission::Unsubmitted;
        }
        if !self.user_stop.load(Ordering::Acquire)
            || input.submission != HerdrSubmission::Unsubmitted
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

    pub fn prepare_input(&self, input: &mut HerdrInputState) -> bool {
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
        input: &mut HerdrInputState,
        submission: HerdrSubmission,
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

/// Runs only on the blocking executor thread, after all Result exits converge.
pub fn finish_execution(token: Option<&CancelToken>) {
    if !herdr_stop_settlement_available() {
        return;
    }
    let Some(state) = token.and_then(CancelToken::herdr_interrupt_state) else {
        return;
    };
    let mut input = state.submission.lock().unwrap_or_else(|e| e.into_inner());
    if input.phase == InputPhase::BeforeInput {
        input.phase = InputPhase::FinishedNoAttempt;
    }
    state.close_before_start(&mut input);
}

/// Runs one execution after its prelaunch check and settles its input phase whatever it returns.
pub(crate) fn observed_execution(
    token: Option<&CancelToken>,
    run: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if prelaunch_closed(token)? {
        return Ok(());
    }
    let result = run();
    finish_execution(token);
    result
}

pub fn prelaunch_closed(token: Option<&CancelToken>) -> Result<bool, String> {
    if !herdr_stop_settlement_available() {
        return Ok(false);
    }
    let Some(state) = token.and_then(CancelToken::herdr_interrupt_state) else {
        return Ok(false);
    };
    let mut input = state
        .submission
        .try_lock()
        .map_err(|_| "herdr turn: input observation busy; turn stays held".to_owned())?;
    Ok(state.close_before_start(&mut input))
}

/// Whether this token's input ended before its first key reached the pane.
#[cfg(unix)]
fn ended_untouched_locked(input: &HerdrInputState) -> bool {
    input.submission == HerdrSubmission::Unsubmitted
        && matches!(
            input.phase,
            InputPhase::FinishedNoAttempt | InputPhase::FinishedUntouched
        )
}

#[cfg(unix)]
pub fn awaits_unsent_rewind(token: &CancelToken) -> bool {
    token.is_completion_cleanup()
        || token.herdr_interrupt_state().is_some_and(|state| {
            let input = state.submission.lock().unwrap_or_else(|e| e.into_inner());
            input.phase == InputPhase::BeforeInput || ended_untouched_locked(&input)
        })
}

#[cfg(all(unix, any(test, feature = "test-support")))]
pub fn ended_untouched(token: &CancelToken) -> bool {
    token.herdr_interrupt_state().is_some_and(|state| {
        ended_untouched_locked(&state.submission.lock().unwrap_or_else(|e| e.into_inner()))
    })
}

#[cfg(unix)]
pub fn ended_untouched_without_stop(token: &CancelToken) -> bool {
    let Some(state) = token.herdr_interrupt_state() else {
        return token.is_completion_cleanup()
            && !token.native_stop.first_key().may_have_written();
    };
    let input = state.submission.lock().unwrap_or_else(|e| e.into_inner());
    ended_untouched_locked(&input) && !state.user_stop.load(Ordering::Acquire)
}

fn observed_input<T>(
    cancel: Option<&CancelToken>,
    nonce: Option<&str>,
    start: impl FnOnce() -> Option<HerdrTurnStart>,
    closed: impl FnOnce(),
    write: impl FnOnce() -> T,
    observe: impl FnOnce(&T) -> (HerdrSubmission, bool),
) -> Result<InputRun<T>, String> {
    let state = cancel
        .filter(|_| herdr_stop_settlement_available())
        .and_then(CancelToken::herdr_interrupt_state);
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
            return Err("herdr turn: the token already began another turn".into());
        }
    }
    let run = write();
    let (submission, untouched) = observe(&run);
    state.finish_input(&mut input, submission, untouched);
    Ok(InputRun::Ran(run))
}
pub fn claude_observed_input(
    cancel: Option<&CancelToken>,
    start: impl FnOnce() -> HerdrTurnStart,
    write: impl FnOnce() -> HostRun,
) -> Result<InputRun<HostRun>, String> {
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
                HostRun::Applied => HerdrSubmission::Submitted,
                HostRun::Indeterminate {
                    confirmed: 1,
                    cause: StopCause::Send(_),
                } => HerdrSubmission::Unknown,
                _ => HerdrSubmission::Unsubmitted,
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
    start: impl FnOnce() -> Option<HerdrTurnStart>,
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
                HostRun::Applied => HerdrSubmission::Submitted,
                HostRun::Indeterminate { .. } if run.enter_attempted => HerdrSubmission::Unknown,
                _ => HerdrSubmission::Unsubmitted,
            };
            (submission, run.composer_untouched())
        },
    )
}
#[cfg(unix)]
pub(crate) fn prepare_interrupt(
    provider: super::ProviderKind,
    owner: &crate::db::dispatched_sessions::hosted_execution::HostedOwner,
    cancel: Option<&CancelToken>,
    cancelled: &str,
) -> Result<(), String> {
    if herdr_stop_settlement_available()
        && let Some(token) = cancel
        && token.try_prepare_herdr_interrupt(provider, owner).is_none()
    {
        return Err(match token.cancelled.load(Ordering::Acquire) {
            true => cancelled.to_string(),
            false => "herdr turn: the token holds another turn's stop state".to_string(),
        });
    }
    Ok(())
}
#[cfg(any(test, feature = "test-support"))]
static BOUNDARY_STOPS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(Default::default);
#[cfg(any(test, feature = "test-support"))]
pub fn stop_at_input_boundary(logical: &str, stop: bool) {
    let mut stops = BOUNDARY_STOPS.lock().unwrap();
    if stop {
        stops.insert(logical.into());
    } else {
        stops.remove(logical);
    }
}
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn test_input_boundary(token: Option<&CancelToken>) {
    if let Some(state) = token.and_then(CancelToken::herdr_interrupt_state)
        && BOUNDARY_STOPS
            .lock()
            .unwrap()
            .contains(&state.owner.logical_key)
    {
        state.user_stop.store(true, Ordering::Release);
    }
}
