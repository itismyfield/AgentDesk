#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderTurnInterruptOutcome {
    pub tmux_session: Option<String>,
    pub sent_keys: bool,
    pub fallback_sigint_pid: Option<u32>,
    pub missing_tmux_session: bool,
    pub sigint_target_missing: bool,
}

pub(in crate::services::discord) const ANONYMOUS_TURN_BRIDGE_TEARDOWN_REASON: &str =
    "turn_bridge_cancelled";
