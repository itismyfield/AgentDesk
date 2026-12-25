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
    logical: &str,
    observe: impl Fn() -> HostStatusObservation,
    ready: impl Fn() -> bool,
    send: impl Fn(&str, &dyn Fn() -> bool) -> InputRun,
    current: &dyn Fn() -> bool,
    poll: Duration,
) -> Outcome {
    let deadline = Instant::now() + PromptReadinessKind::LocalControl.timeout();
    let at_rest = |seen| match seen {
        HostStatusObservation::Silent => true,
        HostStatusObservation::Reported(now) => now.rests(),
        _ => false,
    };
    let still_ready = || current() && at_rest(observe()) && ready() && Instant::now() < deadline;
    loop {
        if !current() {
            return replaced("current");
        }
        let seen = observe();
        if seen == HostStatusObservation::Exited {
            return replaced("exited");
        }
        if at_rest(seen)
            && ready()
            && let Some(Some(result)) =
                composer_lock::try_with_composer_mutation_lock(logical, || {
                    still_ready().then(|| outcome(send(COMMAND, &still_ready)))
                })
        {
            return result;
        }
        if Instant::now() >= deadline {
            return if current() {
                Outcome::TimedOut
            } else {
                replaced("current")
            };
        }
        std::thread::sleep(poll);
    }
}

fn replaced(branch: &str) -> Outcome {
    tracing::warn!(branch, "compact execution unconfirmed");
    Outcome::Refused("채널의 현재 실행을 확인하지 못했습니다".into())
}

fn refused(detail: impl std::fmt::Debug) -> Outcome {
    tracing::warn!(?detail, "compact input refused");
    Outcome::Refused("현재 pane에 입력할 수 있는 상태인지 확인하지 못했습니다".into())
}

fn outcome(run: InputRun) -> Outcome {
    match run {
        InputRun::Applied => Outcome::Sent,
        InputRun::Cancelled { .. } => Outcome::Cancelled,
        InputRun::Refused(InputRefusal::IdentityMismatch) => replaced("identity_mismatch"),
        InputRun::Refused(reason) => refused(reason),
        InputRun::Indeterminate { cause, .. } => Outcome::Indeterminate(format!("{cause:?}")),
    }
}

pub fn send(pane: &HerdrTarget, logical: &str, current: &dyn Fn() -> bool) -> Outcome {
    submit(
        logical,
        || HostStatusObservation::Silent,
        || readiness::control_ready(logical, Some(pane.execution_nonce())),
        |command, current| {
            readiness::compacting(
                logical,
                || {
                    run_plan(
                        &InputTarget::Herdr(pane.clone()),
                        &CurrentPane { pane, current },
                        &TuiInputAction::command(command),
                        None,
                    )
                },
                |run| *run == InputRun::Applied,
            )
        },
        current,
        Duration::from_millis(50),
    )
}
