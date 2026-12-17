#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryRelayOutcome {
    Delivered,
    NoticeOnly,
    SettlementPending,
    PermanentFailure,
    TransientFailure,
}

impl RecoveryRelayOutcome {
    pub(in crate::services::discord) fn delivered(self) -> bool {
        matches!(self, RecoveryRelayOutcome::Delivered)
    }
}
