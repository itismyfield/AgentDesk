//! Existing startup actions stay separate from transcript readiness evidence.
use super::super::input::{self, PromptReadinessKind};
use super::super::startup_dialog::{
    ClaudeStartupDialog, StartupDialogPlan, TrustMenu, detect_claude_startup_dialog,
    plan_startup_dialog_response,
};
use crate::services::provider::CancelToken;
use crate::services::tui_input::submission_tmux::guarded::PaneIdentity;
use std::time::{Duration, Instant};

const MAX_DISMISSALS: usize = 5;
const SETTLE: Duration = Duration::from_millis(500);

pub(super) struct DialogWait {
    readiness: PromptReadinessKind,
    attempts: usize,
    not_before: Option<Instant>,
    trust: Option<(PaneIdentity, bool)>,
}
impl DialogWait {
    pub(super) fn new(readiness: PromptReadinessKind) -> Self {
        Self {
            readiness,
            attempts: 0,
            not_before: None,
            trust: None,
        }
    }
    pub(super) fn poll(
        &mut self,
        session: &str,
        cancel: Option<&CancelToken>,
    ) -> Result<bool, String> {
        if self.readiness == PromptReadinessKind::ProvenWarmFollowup {
            return Ok(false);
        }
        if self.not_before.is_some_and(|at| Instant::now() < at) {
            return Ok(true);
        }
        let observed_pane = PaneIdentity::observe(session);
        let (capture, alive) = super::super::host_input::observe_legacy(session, -80);
        let snapshot = input::prompt_readiness_snapshot_from_capture(capture.as_deref(), alive);
        if let Some((pin, _)) = &self.trust
            && (observed_pane.as_ref() != Some(pin)
                || PaneIdentity::observe(session).as_ref() != Some(pin))
        {
            return Err("Claude workspace trust pane changed".into());
        }
        let legacy_dialog = detect_claude_startup_dialog(&snapshot.pane_tail);
        // A tall pane may fill the log tail with empty rows beneath the trust menu.
        let trust_tail = input::prompt_readiness_snapshot_from_capture(
            capture.as_deref().map(str::trim_end),
            alive,
        )
        .pane_tail;
        let dialog = match legacy_dialog {
            Some(
                ClaudeStartupDialog::ResumeFromSummary | ClaudeStartupDialog::RateLimitFallback,
            ) => legacy_dialog,
            _ => detect_claude_startup_dialog(&trust_tail)
                .filter(|dialog| matches!(dialog, ClaudeStartupDialog::WorkspaceTrust { .. }))
                .or(legacy_dialog),
        };
        let Some(dialog) = dialog else {
            return Ok(self.trust.is_some()
                && (!snapshot.capture_available
                    || self.trust.as_ref().is_some_and(|(_, confirmed)| !confirmed)));
        };
        if self.readiness == PromptReadinessKind::LocalControl {
            return Ok(true);
        }
        match plan_startup_dialog_response(&dialog) {
            StartupDialogPlan::FailUntrustedWorkspace { workspace } => Err(format!(
                "claude tui startup blocked by workspace trust dialog for untrusted path '{workspace}'; refusing to auto-trust; fix the agent/channel workspace mapping so claude does not spawn there"
            )),
            StartupDialogPlan::ConfirmWorkspaceTrust => {
                if self.trust.is_none() {
                    let pin = observed_pane.ok_or("Claude workspace trust pane unavailable")?;
                    self.trust = Some((pin, false));
                }
                let (pin, confirmed) = self.trust.as_mut().expect("trust pane pinned");
                if !*confirmed && self.attempts < MAX_DISMISSALS {
                    self.attempts += 1;
                    if let Some(menu) = TrustMenu::read(&trust_tail) {
                        *confirmed = input::confirm_workspace_trust(
                            session,
                            self.readiness,
                            &dialog,
                            &menu,
                            pin,
                            cancel,
                            SETTLE,
                        )?;
                    }
                    self.not_before = Some(Instant::now() + SETTLE);
                }
                Ok(true)
            }
            StartupDialogPlan::DismissWithEnter => {
                if self.trust.as_ref().is_some_and(|(_, confirmed)| !confirmed) {
                    return Err("Claude workspace trust menu changed before confirmation".into());
                }
                if self.attempts < MAX_DISMISSALS {
                    self.attempts += 1;
                    tracing::info!(
                        session,
                        dialog = dialog.label(),
                        attempt = self.attempts,
                        "dismissing approved Claude startup dialog"
                    );
                    input::dismiss_startup_dialog(session, self.readiness, &dialog, cancel)?;
                    self.not_before = Some(Instant::now() + SETTLE);
                }
                Ok(true)
            }
        }
    }
}
