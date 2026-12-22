//! Readiness waits keep their typed evidence through legacy string adapters.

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
}

impl PreparationHold {
    pub const IDLE_EVIDENCE_PENDING: &str = "idle_evidence_pending";
    pub const COLD_PANE_UNOBSERVED: &str = "cold_pane_unobserved";
    #[cfg(any(test, feature = "test-support"))]
    pub fn before_for_test(session: &str, reason: &'static str, detail: String) -> Self {
        Self::before(session, reason, detail)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn uncertain_for_test(session: &str, detail: String) -> Self {
        Self::uncertain(session, detail)
    }

    pub fn may_requeue(&self) -> bool {
        self.phase == EffectPhase::BeforePayload
    }
}
