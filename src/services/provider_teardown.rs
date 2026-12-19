//! Host-guard verdict a provider turn carries into its sync tmux teardown sites.

#[cfg(unix)]
use crate::domain::provider::ProviderKind;
#[cfg(unix)]
use crate::services::herdr_launch::HERDR_NOT_ADMITTED;
use crate::services::herdr_launch::TmuxCreatePermit;
use crate::services::session_host::ClearedHostSession;

/// Whether the turn's tmux session may be torn down, judged before spawn.
#[derive(Debug)]
pub enum TeardownClearance {
    /// The turn's sessions row is a found legacy row with no host trace.
    Cleared(ClearedHostSession, Option<TmuxCreatePermit>),
    /// The guard kept the session; every teardown effect is skipped.
    Refused(String, Option<TmuxCreatePermit>),
    /// The turn has no session key, so the teardown stays name-only as before.
    Unkeyed(Option<TmuxCreatePermit>),
    /// The turn brought its session back from Herdr: nothing is torn down, and only a pane its
    /// own provider's exit left dead is respawned.
    Returned(Option<TmuxCreatePermit>),
}

impl TeardownClearance {
    pub fn create_permit(&self) -> Option<&TmuxCreatePermit> {
        match self {
            Self::Cleared(_, permit)
            | Self::Refused(_, permit)
            | Self::Unkeyed(permit)
            | Self::Returned(permit) => permit.as_ref(),
        }
    }

    pub(crate) fn is_returned(&self) -> bool {
        matches!(self, Self::Returned(_))
    }

    #[cfg(unix)]
    pub(crate) fn require_tmux(
        clearance: Option<&Self>,
        channel: Option<u64>,
        provider: ProviderKind,
    ) -> Result<TmuxCreatePermit, &'static str> {
        match clearance {
            Some(clearance) => {
                let permit = clearance.create_permit().ok_or(HERDR_NOT_ADMITTED)?;
                permit.verify(channel, provider)?;
                Ok(permit.clone())
            }
            None => TmuxCreatePermit::standalone(channel, provider).ok_or(HERDR_NOT_ADMITTED),
        }
    }
}

/// Session name a teardown may act on; a clearance for another name, a refusal or a
/// missing clearance is `Err`.
#[cfg(unix)]
fn admitted<'a>(
    clearance: Option<&'a TeardownClearance>,
    tmux_name: &str,
) -> Result<Option<&'a ClearedHostSession>, String> {
    let refusal = match clearance {
        Some(TeardownClearance::Cleared(session, _)) if session.name() == tmux_name => {
            return Ok(Some(session));
        }
        Some(TeardownClearance::Unkeyed(_)) => return Ok(None),
        Some(TeardownClearance::Cleared(session, _)) => format!("cleared {}", session.name()),
        Some(TeardownClearance::Refused(reason, _)) => reason.clone(),
        Some(TeardownClearance::Returned(_)) => "a returned session is never torn down".to_string(),
        None => "no teardown clearance".to_string(),
    };
    tracing::warn!(tmux_name, refusal, "host guard kept the tmux session");
    Err(format!(
        "host guard kept tmux session {tmux_name}: {refusal}"
    ))
}

/// Termination audit for `tmux_name` once admitted; `Err` leaves it unrecorded.
#[cfg(unix)]
pub(crate) fn report_tmux_death(
    clearance: Option<&TeardownClearance>,
    tmux_name: &str,
    component: &str,
    code: &str,
    reason: &str,
    last_offset: Option<u64>,
) -> Result<(), String> {
    match admitted(clearance, tmux_name)? {
        Some(session) => crate::services::termination_audit::record_termination_for_cleared(
            session,
            None,
            component,
            code,
            Some(reason),
            last_offset,
        ),
        None => crate::services::termination_audit::record_termination_for_tmux(
            tmux_name,
            None,
            component,
            code,
            Some(reason),
            last_offset,
        ),
    }
    Ok(())
}

/// Audit, exit reason, then kill of `tmux_name`, in that order, once admitted.
#[cfg(unix)]
pub fn teardown_tmux(
    clearance: Option<&TeardownClearance>,
    tmux_name: &str,
    component: &str,
    code: &str,
    reason: &str,
) -> Result<(), String> {
    admitted(clearance, tmux_name)?;
    crate::services::tui_o::cutover::invalidate_codex_first(None, None, Some(tmux_name));
    report_tmux_death(clearance, tmux_name, component, code, reason, None)?;
    crate::services::tmux_diagnostics::record_tmux_exit_reason(tmux_name, reason);
    kill_tmux_preserving_claude_end(tmux_name, reason);
    Ok(())
}

/// Kill a pane already admitted for cleanup, preserving first-writer end evidence when available.
pub fn kill_tmux_preserving_claude_end(name: &str, reason: &str) -> bool {
    let close = || crate::services::session_host::TmuxHost.kill(name, reason);
    #[cfg(unix)]
    return crate::services::claude::tui_session_launch::first_writer_end::kill(name, close);
    #[cfg(not(unix))]
    close()
}

/// Preserve the old binding before cleanup removes the markers of an already-ended pane.
#[cfg(unix)]
pub fn preserve_claude_end_before_missing_cleanup(name: &str) {
    crate::services::claude::tui_session_launch::first_writer_end::before_missing_cleanup(name);
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod test_support;

#[cfg(test)]
#[path = "provider_teardown_tests.rs"]
pub(crate) mod tests;
