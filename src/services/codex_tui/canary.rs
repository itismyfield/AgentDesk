//! Verified source selection is pinned only for the designated test channel.

use super::session::source_observation::{
    CodexSourceMode, SourceLaunchPolicy, codex_source_mode_snapshot,
};

pub const CANARY_CHANNEL: u64 = 1_509_350_778_043_895_902;
pub const CANARY_TMUX: &str = "AgentDesk-codex-adk-codex-tui-e2e";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchTarget<'a> {
    DirectTmux { tmux: &'a str, channel: Option<u64> },
    OutsideDirectTmux,
}

fn classify_target(tmux: &str, channel: Option<u64>) -> LaunchTarget<'_> {
    // The existing Herdr caller uses this sentinel; other inputs retain their direct target.
    if tmux.is_empty() && channel.is_none() {
        LaunchTarget::OutsideDirectTmux
    } else {
        LaunchTarget::DirectTmux { tmux, channel }
    }
}

pub fn enabled_for(tmux: &str) -> bool {
    matches!(classify_target(tmux, None), LaunchTarget::DirectTmux { tmux, .. } if tmux == CANARY_TMUX)
        && codex_source_mode_snapshot() == CodexSourceMode::Verified
}

pub fn launch_policy(tmux: &str, channel: Option<u64>) -> Result<&'static str, &'static str> {
    launch_decision(codex_source_mode_snapshot(), classify_target(tmux, channel))
        .map(SourceLaunchPolicy::as_str)
}

fn launch_decision(
    mode: CodexSourceMode,
    target: LaunchTarget<'_>,
) -> Result<SourceLaunchPolicy, &'static str> {
    match mode {
        CodexSourceMode::Verified
            if matches!(target, LaunchTarget::DirectTmux { tmux, channel }
                if tmux == CANARY_TMUX && channel == Some(CANARY_CHANNEL)) =>
        {
            Ok(SourceLaunchPolicy::Verified)
        }
        CodexSourceMode::Verified => Ok(SourceLaunchPolicy::Legacy),
        mode => mode.launch_decision(),
    }
}
