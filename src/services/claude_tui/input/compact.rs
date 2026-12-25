//! Submit the local Claude command using the input adapter for its pinned execution.
use super::{PromptReadinessKind, TuiInputAction};
use crate::services::claude_tui::{
    composer_lock,
    host_input::{CurrentPane, InputRefusal, InputRun, InputTarget, run_plan},
    readiness,
};
use crate::services::session_host::{HerdrTarget, HostStatusObservation};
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

pub fn submit(
    observe: impl Fn() -> HostStatusObservation,
    ready: impl Fn() -> bool,
    send: impl FnOnce(&str) -> InputRun,
    current: &dyn Fn() -> bool,
) -> Outcome {
    let refused = |what: &str| Outcome::Refused(format!("채널의 현재 {what} 확인하지 못했습니다"));
    let deadline = Instant::now() + PromptReadinessKind::LocalControl.timeout();
    loop {
        if !current() {
            return refused("실행을");
        }
        let at_rest = match observe() {
            HostStatusObservation::Exited => return refused("실행을"),
            HostStatusObservation::Silent => true,
            HostStatusObservation::Reported(now) => now.rests(),
            HostStatusObservation::Unsupported | HostStatusObservation::Unavailable(_) => false,
        };
        if at_rest && ready() {
            break;
        }
        if Instant::now() >= deadline {
            return Outcome::TimedOut;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    match send(COMMAND) {
        InputRun::Applied => Outcome::Sent,
        InputRun::Indeterminate { cause, .. } => Outcome::Indeterminate(format!("{cause:?}")),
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

pub fn send(pane: &HerdrTarget, logical: &str, current: &dyn Fn() -> bool) -> Outcome {
    if !current() {
        return replaced();
    }
    let deadline = Instant::now() + PromptReadinessKind::LocalControl.timeout();
    let ready = || readiness::control_ready(logical, Some(pane.execution_nonce()));
    loop {
        if ready()
            && let Some(Some(result)) =
                composer_lock::try_with_composer_mutation_lock(logical, || {
                    if Instant::now() >= deadline || !ready() {
                        return None;
                    }
                    let current = || current() && ready();
                    Some(outcome(readiness::compacting(
                        logical,
                        || {
                            run_plan(
                                &InputTarget::Herdr(pane.clone()),
                                &CurrentPane {
                                    pane,
                                    current: &current,
                                },
                                &TuiInputAction::command(COMMAND),
                                None,
                            )
                        },
                        |run| *run == InputRun::Applied,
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
