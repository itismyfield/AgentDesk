//! Input lifetime evidence, separate from the provider's submission observation.
use super::CancelToken;
use super::cancel_token_claude_interrupt::{
    HerdrInterruptState, HerdrSubmission, HerdrTurnStart, OwnStart, herdr_stop_settlement_available,
};
use crate::services::claude_tui::host_input::{InputRun as HostRun, StopCause};
use crate::services::tui_o::exact_submission;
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

/// The negative evidence a close rested on: no attempt began, or a typed attempt left it untouched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseBasis {
    NoAttempt,
    Untouched,
}

pub struct HerdrInputState {
    pub submission: HerdrSubmission,
    #[cfg(any(test, feature = "test-support"))]
    pub phase: InputPhase,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) phase: InputPhase,
    pub(crate) exit: Option<ExitDecision>,
    /// Recorded by the close itself, so a later seal still names its evidence.
    pub(crate) closed_from: Option<CloseBasis>,
    /// The execution nonce this input went to, recorded under this lock before any write.
    pub execution: Option<String>,
    /// The executor returned an error: no reader is left to read this turn's terminal.
    pub(crate) failed: bool,
    /// The row pass logged once that the execution ended while its source read nothing.
    pub source_unknown_logged: bool,
}

impl Default for HerdrInputState {
    fn default() -> Self {
        Self {
            submission: HerdrSubmission::Unsubmitted,
            phase: InputPhase::BeforeInput,
            exit: None,
            closed_from: None,
            execution: None,
            failed: false,
            source_unknown_logged: false,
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
        self.close_observed(input, self.user_stop.load(Ordering::Acquire))
    }

    /// Closes on one stop observation `stop`, so a caller deciding more from it sees one instant.
    fn close_observed(&self, input: &mut HerdrInputState, stop: bool) -> bool {
        if !herdr_stop_settlement_available() {
            return false;
        }
        if input.phase == InputPhase::Closed {
            return input.submission == HerdrSubmission::Unsubmitted;
        }
        if !stop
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
        input.closed_from = Some(match input.phase {
            InputPhase::FinishedUntouched => CloseBasis::Untouched,
            _ => CloseBasis::NoAttempt,
        });
        input.phase = InputPhase::Closed;
        true
    }

    /// Nonblocking diagnostic: contention is not proof that nothing was written.
    pub fn closed_probe(&self) -> Option<bool> {
        self.submission.try_lock().ok().map(|input| {
            input.phase == InputPhase::Closed && input.submission == HerdrSubmission::Unsubmitted
        })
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

/// Runs only on the blocking executor thread, after all Result exits converge; `failed` is an `Err`.
pub fn finish_execution(token: Option<&CancelToken>, failed: bool) {
    if !herdr_stop_settlement_available() && exact_submission::logical_key().is_none() {
        return;
    }
    let Some(state) = token.and_then(CancelToken::herdr_interrupt_state) else {
        return;
    };
    let mut input = state.submission.lock().unwrap_or_else(|e| e.into_inner());
    input.failed |= failed;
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
    finish_execution(token, result.is_err());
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BeforeStartProof {
    pub owner: crate::db::dispatched_sessions::hosted_execution::HostedOwner,
    pub turn_nonce: String,
    pub generation: u64,
    pub basis: CloseBasis,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExitDecision {
    Normal,
    Hold,
    PolicyClose(BeforeStartProof),
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Runs inside a seal after its one stop observation, where a concurrent stop can land.
    pub static EXIT_OBSERVED: std::cell::Cell<Option<fn(&HerdrInterruptState)>> =
        const { std::cell::Cell::new(None) };
}

pub fn seal_exit(token: &CancelToken, cancelled: bool, terminal_admitted: bool) -> ExitDecision {
    let exception = !herdr_stop_settlement_available() || cancelled || terminal_admitted;
    if exception {
        return ExitDecision::Normal;
    }
    let Some(state) = token.herdr_interrupt_state() else {
        return ExitDecision::Normal;
    };
    let Ok(mut input) = state.submission.try_lock() else {
        return ExitDecision::Hold;
    };
    if let Some(sealed) = &input.exit {
        return sealed.clone();
    }
    // One stop observation decides both the close and the hold: a stop taken after it is late.
    let stop = state.user_stop.load(Ordering::Acquire);
    let closed = !exception
        && matches!(
            input.phase,
            InputPhase::FinishedNoAttempt | InputPhase::FinishedUntouched | InputPhase::Closed
        )
        && state.close_observed(&mut input, stop)
        && token.turn_nonce().is_some();
    #[cfg(any(test, feature = "test-support"))]
    if let Some(hook) = EXIT_OBSERVED.with(std::cell::Cell::get) {
        hook(&state);
    }
    let decision = if exception {
        ExitDecision::Normal
    } else if let (true, Some(basis)) = (closed, input.closed_from) {
        ExitDecision::PolicyClose(BeforeStartProof {
            owner: state.owner.clone(),
            turn_nonce: token.turn_nonce().unwrap().to_owned(),
            generation: token.claude_interrupt_generation(),
            basis,
        })
    } else if stop || (input.submission != HerdrSubmission::Unsubmitted && !input.failed) {
        // A failed executor left no reader for the terminal: without a stop it ends as main does.
        ExitDecision::Hold
    } else {
        ExitDecision::Normal
    };
    input.exit = Some(decision.clone());
    decision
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

/// Seals a normal exit for an attempt that ended before its first key with no stop taken, so its
/// row can be rewound: a stop taken after this is late. False changes nothing.
#[cfg(unix)]
pub fn seal_untouched_exit(token: &CancelToken) -> bool {
    let Some(state) = token.herdr_interrupt_state() else {
        return token.is_completion_cleanup()
            && !token.native_stop.receipt_sink().may_have_written();
    };
    let mut input = state.submission.lock().unwrap_or_else(|e| e.into_inner());
    let untouched = ended_untouched_locked(&input)
        && !state.user_stop.load(Ordering::Acquire)
        && matches!(input.exit, None | Some(ExitDecision::Normal));
    if untouched {
        input.exit = Some(ExitDecision::Normal);
    }
    untouched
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
        .filter(|_| herdr_stop_settlement_available() || exact_submission::logical_key().is_some())
        .and_then(CancelToken::herdr_interrupt_state);
    let Some(state) = state else {
        exact_submission::begin_input()?;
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
        || {
            let run = write();
            exact_submission::observe_untouched(run.composer_untouched());
            run
        },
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
    if (herdr_stop_settlement_available() || exact_submission::logical_key().is_some())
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
