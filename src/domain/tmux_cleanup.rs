#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TmuxCleanupPolicy {
    PreserveSession,
    PreserveSessionForQueue,
    CleanupSession {
        termination_reason_code: Option<&'static str>,
    },
}

impl TmuxCleanupPolicy {
    pub const fn should_cleanup_tmux(self) -> bool {
        matches!(self, Self::CleanupSession { .. })
    }
}
