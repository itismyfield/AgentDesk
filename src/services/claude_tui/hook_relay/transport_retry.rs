//! Which failed sends of a queued hook request are sent again as the same request file.

use std::fmt;
use std::time::Duration;

use crate::services::claude_tui::hook_server::HookEventKind;

/// Pause before a failed transport is retried, so a receiver that is down is not spun on.
const TRANSPORT_RETRY_BACKOFF: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RelayFailure {
    Status(u16),
    Transport(String),
    Other(String),
}

impl fmt::Display for RelayFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Status(status) => write!(f, "hook receiver returned HTTP {status}"),
            Self::Transport(error) => write!(f, "post hook event: {error}"),
            Self::Other(error) => f.write_str(error),
        }
    }
}

impl From<String> for RelayFailure {
    fn from(error: String) -> Self {
        Self::Other(error)
    }
}

pub(super) fn retries(provider: &str, event: &str, error: &RelayFailure) -> bool {
    let transport = match error {
        RelayFailure::Status(425) => return true,
        RelayFailure::Status(502..=504) | RelayFailure::Transport(_) => true,
        RelayFailure::Status(_) | RelayFailure::Other(_) => false,
    };
    let evidence = matches!(
        HookEventKind::from_path(event),
        HookEventKind::SessionStart | HookEventKind::SessionState | HookEventKind::StopFailure
    );
    if !(provider == "claude" && evidence && transport) {
        return false;
    }
    std::thread::sleep(TRANSPORT_RETRY_BACKOFF);
    true
}
