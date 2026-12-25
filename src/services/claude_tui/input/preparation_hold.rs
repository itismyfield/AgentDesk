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
    pub unproven: Option<crate::services::claude_tui::readiness::Unproven>,
}

impl PreparationHold {
    pub const IDLE_EVIDENCE_PENDING: &str = "idle_evidence_pending";
    pub const COLD_PANE_UNOBSERVED: &str = "cold_pane_unobserved";
    #[cfg(any(test, feature = "test-support"))]
    pub fn before_for_test(session: &str, reason: &'static str, detail: String) -> Self {
        Self {
            target: session.into(),
            reason,
            phase: EffectPhase::BeforePayload,
            detail,
            unproven: None,
        }
    }

    pub fn may_requeue(&self) -> bool {
        self.phase == EffectPhase::BeforePayload
    }
}
