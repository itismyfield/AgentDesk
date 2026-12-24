use super::session::source_observation::{CodexSourceMode, codex_source_mode_snapshot};

pub const CANARY_CHANNEL: u64 = 1_509_350_778_043_895_902;
pub const CANARY_TMUX: &str = "AgentDesk-codex-adk-codex-tui-e2e";

pub fn enabled_for(tmux: &str) -> bool {
    tmux == CANARY_TMUX && codex_source_mode_snapshot() == CodexSourceMode::Verified
}
