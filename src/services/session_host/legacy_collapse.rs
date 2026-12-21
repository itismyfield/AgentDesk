//! Named bool collapses of the three-state probes, so each lossy call site
//! stays countable while it keeps today's semantics.

use super::model::{HostKind, HostLiveness, HostPresence, HostSessionRef};
use super::tmux_host::TmuxHost;
use super::traits::InteractiveSessionHost;

/// Same answer as `platform::tmux::has_session`: `ProbeFailed` reads as missing.
pub(crate) fn probe_failed_to_missing(presence: HostPresence) -> bool {
    presence == HostPresence::Present
}

/// Only a confirmed dead pane counts as dead; `ProbeError` preserves.
pub fn dead_only_if_dead_or_absent(liveness: HostLiveness) -> bool {
    liveness == HostLiveness::DeadOrAbsent
}

/// The existing bool probe unchanged, including its unbounded `list-panes`.
/// A Herdr ref never reaches tmux and reads as not-dead.
pub(crate) fn has_live_pane_bool(session: HostSessionRef<'_>) -> bool {
    if session.kind == HostKind::Herdr {
        return true;
    }
    debug_assert_eq!(session.kind, HostKind::Tmux);
    TmuxHost.legacy_has_live_pane(session.name)
}

/// `probe_failed_to_missing` over the tmux presence probe, taking the name.
pub fn tmux_present_bool(name: &str) -> bool {
    probe_failed_to_missing(TmuxHost.presence(HostSessionRef::tmux(name)))
}

/// `has_live_pane_bool` for a tmux session name.
pub fn tmux_live_pane_bool(name: &str) -> bool {
    has_live_pane_bool(HostSessionRef::tmux(name))
}
