//! Submit the local Claude command using the input adapter for its pinned execution.
use super::{PromptReadinessKind, TuiInputAction};
use crate::services::claude_tui::{
    composer_lock,
    host_input::{CurrentPane, InputRefusal, InputRun, InputTarget, MutationGate, run_plan},
    readiness,
};
use crate::services::session_host::{
    HerdrTarget, HostError, HostMutation, HostStatusObservation, Osc7501State, SubmitAck,
};
use std::time::{Duration, Instant};

const COMMAND: &str = "/compact";

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    TimedOut,
    Cancelled,
    Refused(String),
    Indeterminate(String),
}

/// Submits the command to a session whose program reports its status, once it is not working. The
/// channel owner supplies a new observation of the original execution.
pub fn submit(
    observe: impl Fn() -> HostStatusObservation,
    send: impl FnOnce(&str) -> Result<SubmitAck, HostError>,
    current: &dyn Fn() -> bool,
) -> Outcome {
    let refused = |what: &str| Outcome::Refused(format!("채널의 현재 {what} 확인하지 못했습니다"));
    let deadline = Instant::now() + PromptReadinessKind::LocalControl.timeout();
    loop {
        if !current() {
            return refused("실행을");
        }
        match observe() {
            HostStatusObservation::Exited => return refused("실행을"),
            HostStatusObservation::Silent => break,
            HostStatusObservation::Reported(now)
                if !matches!(now.state, Osc7501State::Working | Osc7501State::Blocked) =>
            {
                break;
            }
            _ if Instant::now() >= deadline => return Outcome::TimedOut,
            _ => std::thread::sleep(Duration::from_millis(500)),
        }
    }
    match send(COMMAND).map(|ack| ack.mutation) {
        Ok(HostMutation::Confirmed) => Outcome::Sent,
        Ok(HostMutation::Indeterminate(cause)) => Outcome::Indeterminate(cause),
        not_sent => {
            tracing::warn!(?not_sent, "compact input refused");
            refused("세션이 입력을 받는지")
        }
    }
}

fn replaced() -> Outcome {
    Outcome::Refused("채널의 현재 Claude 실행을 확인하지 못했습니다".into())
}

fn refused(detail: impl std::fmt::Debug) -> Outcome {
    tracing::warn!(?detail, "Claude compact input refused");
    Outcome::Refused("현재 Claude pane에 입력할 수 있는 상태인지 확인하지 못했습니다".into())
}

fn outcome(run: InputRun) -> Outcome {
    match run {
        InputRun::Applied => Outcome::Sent,
        InputRun::Cancelled { .. } => Outcome::Cancelled,
        InputRun::Refused(InputRefusal::IdentityMismatch) => replaced(),
        InputRun::Refused(reason) => refused(reason),
        InputRun::Indeterminate { cause, .. } => Outcome::Indeterminate(format!("{cause:?}")),
    }
}

/// The channel owner supplies a new observation of the original execution before each key.
pub fn send(pane: &HerdrTarget, logical: &str, current: &dyn Fn() -> bool) -> Outcome {
    if !current() {
        return replaced();
    }
    let deadline = Instant::now() + PromptReadinessKind::LocalControl.timeout();
    let ready = || {
        pane.capture_ansi(-80)
            .is_some_and(|screen| readiness::control_composer_clear(&screen))
            && readiness::control_ready(logical, Some(pane.execution_nonce()))
    };
    loop {
        if ready()
            && let Some(Some(result)) =
                composer_lock::try_with_composer_mutation_lock(logical, || {
                    if Instant::now() >= deadline || !ready() {
                        return None;
                    }
                    let gate = ClaudeCompactPane {
                        inner: CurrentPane { pane, current },
                        logical,
                        initial_writes: pane.writes(),
                    };
                    let actions = [
                        TuiInputAction::Literal(COMMAND.into()),
                        TuiInputAction::Enter,
                    ];
                    Some(outcome(run_plan(
                        &InputTarget::Herdr(pane.clone()),
                        &gate,
                        &actions,
                        None,
                    )))
                })
        {
            return result;
        }
        if Instant::now() >= deadline {
            return if current() {
                Outcome::TimedOut
            } else {
                replaced()
            };
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

struct ClaudeCompactPane<'a> {
    inner: CurrentPane<'a>,
    logical: &'a str,
    initial_writes: u64,
}

impl MutationGate for ClaudeCompactPane<'_> {
    fn admit(&self, session: &str) -> Result<(), InputRefusal> {
        if self.inner.writes() > self.initial_writes
            && (!self
                .inner
                .pane
                .capture_ansi(-80)
                .is_some_and(|screen| readiness::control_command_staged(&screen, COMMAND))
                || !readiness::control_ready(self.logical, Some(self.inner.pane.execution_nonce())))
        {
            return Err(InputRefusal::Unknown);
        }
        self.inner.admit(session)
    }

    fn readmit(&self, session: &str, _writes: u64) -> Result<(), InputRefusal> {
        self.admit(session)
    }

    fn writes(&self) -> u64 {
        self.inner.writes()
    }

    fn discard(&self) {
        self.inner.discard();
    }
}
