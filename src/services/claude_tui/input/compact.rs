//! Submit the local Claude command using the input adapter for its pinned execution.
use super::{
    PromptReadinessKind, TuiInputAction, final_prompt_ready, prompt_readiness_snapshot_from_capture,
};
use crate::services::claude_tui::{
    composer_lock,
    host_input::{CurrentPane, InputRefusal, InputRun, InputTarget, run_plan},
    readiness,
};
use crate::services::session_host::{
    HerdrTarget, HostMutation, HostSessionRef, HostStatusObservation, InteractiveSessionHost,
    Osc7501State,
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
    host: &dyn InteractiveSessionHost,
    session: HostSessionRef<'_>,
    current: &dyn Fn() -> bool,
) -> Outcome {
    let deadline = Instant::now() + PromptReadinessKind::LocalControl.timeout();
    loop {
        if !current() {
            return replaced();
        }
        match host.observe_status(session) {
            HostStatusObservation::Exited => return replaced(),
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
    match host.submit_input(session, COMMAND).map(|ack| ack.mutation) {
        Ok(HostMutation::Confirmed) => Outcome::Sent,
        Ok(HostMutation::Indeterminate(cause)) => Outcome::Indeterminate(cause),
        Ok(HostMutation::Refused(why)) => refused(why),
        Err(error) => refused(error),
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
        pane.capture_checked(-80).ok().is_some_and(|screen| {
            !readiness::idle::focus_modal(&screen)
                && final_prompt_ready(&prompt_readiness_snapshot_from_capture(Some(&screen), true))
        })
    };
    loop {
        if ready()
            && let Some(Some(result)) =
                composer_lock::try_with_composer_mutation_lock(logical, || {
                    if Instant::now() >= deadline || !ready() {
                        return None;
                    }
                    let gate = CurrentPane { pane, current };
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
