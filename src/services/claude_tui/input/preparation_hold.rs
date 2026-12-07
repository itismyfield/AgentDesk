//! Readiness waits keep their typed evidence through legacy string adapters.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectPhase {
    BeforePayload,
    PayloadUncertain,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparationHold {
    pub target: String,
    pub reason: &'static str,
    pub phase: EffectPhase,
    pub(crate) detail: String,
    /// A modal refused the pane at the capture before any key; legacy callers read the reason.
    pub modal: bool,
    /// The readiness wait ended idle with nothing in flight: no look clears it, and its kind says
    /// whether the input is retained or refused for good.
    pub unproven: Option<crate::services::claude_tui::readiness::Unproven>,
    /// The wait saw an active turn on the owner's verified execution.
    pub confirmed_turn: bool,
}

impl PreparationHold {
    pub const IDLE_EVIDENCE_PENDING: &str = "idle_evidence_pending";
    pub const COLD_PANE_UNOBSERVED: &str = "cold_pane_unobserved";
    pub const HERDR_SCREEN_UNPROVEN: &str = "herdr_screen_unproven";
    pub const OWNER_READINESS_DEADLINE: &str = "readiness_deadline";

    pub fn waits_for_idle_evidence(&self) -> bool {
        self.may_requeue()
            && self.reason == Self::IDLE_EVIDENCE_PENDING
            && !self.modal
            && self.unproven.is_none()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn before_for_test(session: &str, reason: &'static str, detail: String) -> Self {
        Self::before(session, reason, detail)
    }

    pub(crate) fn before(session: &str, reason: &'static str, detail: String) -> Self {
        crate::services::claude_tui::composer_lock::guard_draft(
            session,
            crate::services::claude_tui::composer_lock::DraftGuard::RecoveryRequired,
        );
        Self {
            target: session.into(),
            reason,
            phase: EffectPhase::BeforePayload,
            detail,
            modal: false,
            unproven: None,
            confirmed_turn: false,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn uncertain_for_test(session: &str, detail: String) -> Self {
        Self::uncertain(session, detail)
    }

    pub(crate) fn uncertain(session: &str, detail: String) -> Self {
        crate::services::claude_tui::composer_lock::guard_draft(
            session,
            crate::services::claude_tui::composer_lock::DraftGuard::RecoveryRequired,
        );
        Self {
            target: session.into(),
            reason: "submission_uncertain",
            phase: EffectPhase::PayloadUncertain,
            detail,
            modal: false,
            unproven: None,
            confirmed_turn: false,
        }
    }

    /// The readiness wait timed out; `unproven` when the source idled with no turn or fence open.
    pub(crate) fn evidence_pending(
        session: &str,
        detail: String,
        unproven: Option<crate::services::claude_tui::readiness::Unproven>,
    ) -> Self {
        Self {
            unproven,
            ..Self::before(session, Self::IDLE_EVIDENCE_PENDING, detail)
        }
    }

    pub fn may_requeue(&self) -> bool {
        self.phase == EffectPhase::BeforePayload
    }
}

pub(super) fn warm_timeout(
    session: &str,
    path: Option<&std::path::Path>,
    error: String,
    stop: super::super::readiness::Stopped,
) -> Result<(), String> {
    use super::super::readiness;
    const PANE_DIED: &str = "claude tui session died before prompt input was ready";
    let hold = || PreparationHold::evidence_pending(session, error, stop.unproven);
    #[cfg(unix)]
    if let Some(turn) = stop.turn
        && super::super::owner_input::epoch().is_some_and(|epoch| turn.matches_epoch(&epoch))
    {
        use crate::services::session_host::{
            HostLiveness, HostSessionRef, InteractiveSessionHost, TmuxHost,
        };
        if TmuxHost.liveness(HostSessionRef::tmux(session)) != HostLiveness::Live {
            return Err(PANE_DIED.into());
        }
        readiness::watch_confirmed_turn(session, path, turn);
        return Err(SubmissionError::Held(PreparationHold {
            confirmed_turn: true,
            ..hold()
        })
        .into_legacy());
    }
    if !host_input::legacy_pane_alive(session) {
        return Err(PANE_DIED.into());
    }
    readiness::watch_current(session, path);
    Err(SubmissionError::Held(hold()).into_legacy())
}

pub(crate) fn readiness_failure(session: &str, error: String) -> SubmissionError {
    if error == PreparationHold::OWNER_READINESS_DEADLINE {
        return SubmissionError::Held(PreparationHold::before(
            session,
            PreparationHold::OWNER_READINESS_DEADLINE,
            error,
        ));
    }
    if !is_prompt_ready_timeout_error(&error) {
        return guarded_outcome::readiness_error(session, error);
    }
    let capture = host_input::observe_draft(session);
    if let Some(reason) = composer_refusal(session, capture.as_deref()) {
        return SubmissionError::Held(PreparationHold::before(session, reason, error));
    }
    guarded_outcome::readiness_error(session, error)
}

#[cfg(unix)]
pub(super) fn idle_stash_stopped(
    session: &str,
    error: SubmissionError,
    modal: bool,
) -> SubmissionError {
    use crate::services::tui_input::submission::Refusal;
    use host_input::{InputRefusal, InputRun};
    match error {
        SubmissionError::Guarded(InputRun::Refused(InputRefusal::Composer(
            Refusal::NotReady | Refusal::CaptureUnavailable | Refusal::WriterContended,
        ))) => SubmissionError::Held(PreparationHold {
            target: session.into(),
            reason: "composer_not_ready",
            phase: EffectPhase::BeforePayload,
            detail: "claude tui idle preparation held before payload".into(),
            modal,
            unproven: None,
            confirmed_turn: false,
        }),
        other => other,
    }
}
