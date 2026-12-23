//! Submit the local Claude command using the input adapter for its pinned execution.
use super::{
    PromptReadinessKind, SubmissionError, TuiInputAction, is_prompt_ready_cancelled_error,
    is_prompt_ready_timeout_error, submission,
};
use crate::services::claude_tui::{
    composer_lock,
    host_input::{InputRefusal, InputRun, InputTarget, MutationGate, run_plan},
    readiness,
};
use crate::services::session_host::HerdrTarget;
use crate::services::tui_input::submission_tmux::guarded::PaneIdentity;
use crate::services::tui_prompt_dedupe::binding_context::{
    SpawnNonceMarker, observe_spawn_nonce_marker,
};
use std::time::{Duration, Instant};

const COMMAND: &str = "/compact";

#[derive(PartialEq, Eq)]
pub enum Target {
    Tmux {
        pin: PaneIdentity,
        nonce: SpawnNonceMarker,
    },
    Herdr(HerdrTarget),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    TimedOut,
    Cancelled,
    Refused(String),
    Indeterminate(String),
}

impl Target {
    pub fn tmux(session: &str) -> Option<Self> {
        let nonce = observe_spawn_nonce_marker(session);
        if nonce == SpawnNonceMarker::Unreadable {
            return None;
        }
        Some(Self::Tmux {
            pin: PaneIdentity::observe(session)?,
            nonce,
        })
    }

    /// The channel owner supplies a new observation of the original execution before each key.
    pub fn send(&self, logical: &str, current: &dyn Fn() -> bool) -> Outcome {
        if !current() {
            return replaced();
        }
        match self {
            Self::Tmux { pin, .. } => {
                let control = TmuxControl { pin, current };
                match submission::send_inner(
                    logical,
                    COMMAND,
                    PromptReadinessKind::LocalControl,
                    None,
                    Some(&control),
                ) {
                    Ok(()) => Outcome::Sent,
                    Err(SubmissionError::Guarded(run)) => outcome(run),
                    Err(error) => {
                        let detail = error.into_legacy();
                        if is_prompt_ready_timeout_error(&detail) {
                            Outcome::TimedOut
                        } else if is_prompt_ready_cancelled_error(&detail) {
                            Outcome::Cancelled
                        } else {
                            refused(detail)
                        }
                    }
                }
            }
            Self::Herdr(pane) => send_herdr(pane, logical, current),
        }
    }
}

pub(in crate::services::claude_tui) struct TmuxControl<'a> {
    pin: &'a PaneIdentity,
    current: &'a dyn Fn() -> bool,
}

impl TmuxControl<'_> {
    pub(in crate::services::claude_tui) fn current(&self) -> bool {
        (self.current)()
    }

    pub(in crate::services::claude_tui) fn pin(&self) -> &PaneIdentity {
        self.pin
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

fn send_herdr(pane: &HerdrTarget, logical: &str, current: &dyn Fn() -> bool) -> Outcome {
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

pub(crate) struct CurrentPane<'a> {
    pub(crate) pane: &'a HerdrTarget,
    pub(crate) current: &'a dyn Fn() -> bool,
}

impl MutationGate for CurrentPane<'_> {
    fn admit(&self, session: &str) -> Result<(), InputRefusal> {
        if !(self.current)() {
            return Err(InputRefusal::IdentityMismatch);
        }
        match self.pane.writes() {
            0 => self.pane.admit(session),
            written => self.pane.readmit(session, written),
        }
    }

    fn readmit(&self, session: &str, _writes: u64) -> Result<(), InputRefusal> {
        self.admit(session)
    }

    fn writes(&self) -> u64 {
        self.pane.writes()
    }

    fn discard(&self) {
        self.pane.discard();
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
