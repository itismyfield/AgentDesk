use std::path::PathBuf;

#[cfg(unix)]
use crate::services::claude_tui::session::{
    self, ClaudeTuiLaunchConfig, ClaudeTuiLaunchSettings, ClaudeTuiSessionFiles,
};

use super::model::{
    HostCapabilities, HostError, HostKind, HostLiveness, HostMutation, HostPresence, HostSessionRef,
};

/// Observation and non-destructive input on one hosted session. Synchronous:
/// callers keep their own `spawn_blocking`, timeouts and fallback values.
pub trait InteractiveSessionHost: Send + Sync {
    fn submit(
        &self,
        target: super::submit::AuthorizedHostTarget<'_>,
        payload: super::submit::SubmitPayload<'_>,
    ) -> super::submit::SubmitOutcome {
        super::submit::submit(self.kind(), target, payload)
    }
    /// Starts a launch its owner prepared and admitted; the reply is the create's, never a bind.
    fn create(&self, request: super::create::HostCreate<'_>) -> super::create::CreateOutcome {
        super::create::create(self.kind(), request)
    }
    #[cfg(unix)]
    fn prepare_claude_tui_launch(
        &self,
        config: &ClaudeTuiLaunchConfig,
        launch: ClaudeTuiLaunchSettings<'_>,
        owner_first_submit: bool,
    ) -> Result<ClaudeTuiSessionFiles, String> {
        session::prepare_claude_tui_launch_with_continuation_owner(
            config,
            launch,
            owner_first_submit,
        )
    }
    fn kind(&self) -> HostKind;
    fn capabilities(&self) -> HostCapabilities;
    fn idle_cleanup_support(&self) -> Result<(), &'static str> {
        super::idle_cleanup::support(self.kind(), self.capabilities())
    }
    /// Closes only the proved idle execution; a new input after proof must veto the close.
    /// Repeating a close for the same execution must not close again.
    fn cleanup_idle(
        &self,
        request: super::IdleCleanupRequest<'_>,
    ) -> Result<bool, super::IdleCleanupPreserved> {
        self.idle_cleanup_support()
            .map_err(|reason| (reason, None))?;
        super::idle_cleanup::cleanup(self.kind(), request)
    }
    fn sweep_idle_workspaces(&self, _request: &super::IdleWorkspaceSweep<'_>) {}
    fn presence(&self, session: HostSessionRef<'_>) -> HostPresence;
    fn liveness(&self, session: HostSessionRef<'_>) -> HostLiveness;
    fn send_text(&self, session: HostSessionRef<'_>, text: &str)
    -> Result<HostMutation, HostError>;
    fn send_keys(
        &self,
        session: HostSessionRef<'_>,
        keys: &[&str],
    ) -> Result<HostMutation, HostError>;
    fn interrupt(&self, session: HostSessionRef<'_>) -> Result<HostMutation, HostError>;
    /// Consumes the existing owner's warrant; close replies remain distinct from proven exit.
    fn terminate(
        &self,
        warrant: crate::services::termination_audit::host_terminate::HostTerminateWarrant<'_>,
    ) -> crate::services::termination_audit::host_terminate::HostTerminateEffect {
        super::termination::terminate(self.kind(), warrant)
    }
    /// Reads a durable execution on its stored endpoint again; nothing is created, sent or closed.
    #[cfg(unix)]
    fn recover(&self, request: super::recover::HostRecover<'_>) -> super::recover::HostRecovery {
        super::recover::recover(self.kind(), request)
    }
    /// `scroll_back` follows `platform::tmux::capture_pane` (negative = history).
    fn capture_screen(
        &self,
        session: HostSessionRef<'_>,
        scroll_back: i32,
    ) -> Result<String, HostError>;
    fn capture_claude_dialog(
        &self,
        session: HostSessionRef<'_>,
    ) -> Result<Option<crate::services::claude_tui::dialog::DialogKind>, HostError> {
        self.capture_screen(session, 0)
            .map(|pane| crate::services::claude_tui::dialog::dialog_kind(&pane))
    }
    fn current_working_dir(
        &self,
        session: HostSessionRef<'_>,
    ) -> Result<Option<PathBuf>, HostError>;
    fn execution_pid(&self, session: HostSessionRef<'_>) -> Result<Option<u32>, HostError>;

    /// Checks that the pinned hosted execution still owns its provider process.
    #[cfg(unix)]
    fn verify_stale_turn_execution(&self, _target: &super::HerdrTarget) -> bool {
        false
    }
}
