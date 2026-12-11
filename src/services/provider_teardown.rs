//! Host-guard verdict a provider turn carries into its sync tmux teardown sites.

use crate::services::herdr_launch::{HERDR_NOT_ADMITTED, TmuxCreatePermit};
use crate::services::provider::ProviderKind;
use crate::services::session_host::ClearedHostSession;

#[derive(Debug)]
pub enum TeardownVerdict {
    Cleared(ClearedHostSession),
    Refused(String),
    Unkeyed,
    Returned,
}

#[derive(Debug)]
pub struct TeardownClearance {
    verdict: TeardownVerdict,
    create_permit: Option<TmuxCreatePermit>,
}

impl TeardownClearance {
    pub fn cleared(session: ClearedHostSession, create_permit: Option<TmuxCreatePermit>) -> Self {
        Self {
            verdict: TeardownVerdict::Cleared(session),
            create_permit,
        }
    }

    pub fn refused(reason: impl Into<String>, create_permit: Option<TmuxCreatePermit>) -> Self {
        Self {
            verdict: TeardownVerdict::Refused(reason.into()),
            create_permit,
        }
    }

    pub fn unkeyed(create_permit: Option<TmuxCreatePermit>) -> Self {
        Self {
            verdict: TeardownVerdict::Unkeyed,
            create_permit,
        }
    }

    pub fn returned(create_permit: Option<TmuxCreatePermit>) -> Self {
        Self {
            verdict: TeardownVerdict::Returned,
            create_permit,
        }
    }

    pub fn is_returned(&self) -> bool {
        matches!(self.verdict, TeardownVerdict::Returned)
    }

    pub fn verdict(&self) -> &TeardownVerdict {
        &self.verdict
    }

    pub fn create_permit(&self) -> Option<&TmuxCreatePermit> {
        self.create_permit.as_ref()
    }

    pub fn tmux_create_permit(
        &self,
        channel_id: Option<u64>,
        provider: &ProviderKind,
    ) -> Result<&TmuxCreatePermit, &'static str> {
        self.create_permit
            .as_ref()
            .filter(|permit| permit.admits(channel_id, provider))
            .ok_or(HERDR_NOT_ADMITTED)
    }
}

pub fn require_tmux_create_permit(
    clearance: Option<&TeardownClearance>,
    channel_id: Option<u64>,
    provider: ProviderKind,
) -> Result<TmuxCreatePermit, &'static str> {
    match clearance {
        Some(clearance) => clearance.tmux_create_permit(channel_id, &provider).cloned(),
        None => TmuxCreatePermit::from_policy(channel_id, provider),
    }
}

#[cfg(unix)]
fn admitted<'a>(
    clearance: Option<&'a TeardownClearance>,
    tmux_name: &str,
) -> Result<Option<&'a ClearedHostSession>, String> {
    let refusal = match clearance.map(TeardownClearance::verdict) {
        Some(TeardownVerdict::Cleared(session)) if session.name() == tmux_name => {
            return Ok(Some(session));
        }
        Some(TeardownVerdict::Unkeyed) => return Ok(None),
        Some(TeardownVerdict::Cleared(session)) => format!("cleared {}", session.name()),
        Some(TeardownVerdict::Refused(reason)) => reason.clone(),
        Some(TeardownVerdict::Returned) => "a returned session is never torn down".to_string(),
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
