use std::path::PathBuf;
use std::process::Output;

#[cfg(unix)]
use super::create::{HostCreate, Request as CreateRequest, TmuxCreate, TmuxPlace};
use super::model::{
    HostCapabilities, HostError, HostKey, HostKind, HostLiveness, HostMutation, HostPresence,
    HostSessionRef,
};
use super::submit::{InputSource, SubmitPayload};
use super::traits::InteractiveSessionHost;
use crate::services::platform::tmux;

#[cfg(unix)]
mod fifo;
pub(super) mod input;

/// Adapter over platform probes and input executors, retaining their transport behaviour.
pub struct TmuxHost;

fn map_output(result: Result<Output, String>) -> Result<HostMutation, HostError> {
    match result {
        Ok(output) if output.status.success() => Ok(HostMutation::Confirmed),
        Ok(output) => Err(HostError::Transport(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        )),
        Err(error) => Err(HostError::Transport(error)),
    }
}

/// The physical tmux create of an admitted launch.
#[cfg(unix)]
pub(super) fn create(request: &TmuxCreate<'_>) -> Result<Output, String> {
    let (session, dir, command) = (request.session, request.working_dir, request.command);
    match request.place {
        TmuxPlace::NewSession(identity) => {
            tmux::create_session_with_identity(session, dir, command, identity)
        }
        TmuxPlace::DeadPane => tmux::respawn_dead_pane(session, dir, command),
    }
}

/// tmux `send-keys` name of a host key.
pub fn tmux_key_name(key: HostKey) -> &'static str {
    match key {
        HostKey::Enter => "Enter",
        HostKey::Escape => "Escape",
        HostKey::CtrlU => "C-u",
        HostKey::CtrlE => "C-e",
        HostKey::CtrlS => "C-s",
        HostKey::Left => "Left",
        HostKey::Right => "Right",
        HostKey::Up => "Up",
        HostKey::Down => "Down",
        HostKey::Backspace => "BSpace",
    }
}

impl TmuxHost {
    /// A new detached session running the prepared command; the launch keeps tmux's raw result.
    #[cfg(unix)]
    pub(crate) fn create_session(
        &self,
        session: &str,
        working_dir: Option<&str>,
        command: &str,
        identity: &crate::domain::session_identity::managed::ManagedIdentity,
    ) -> Result<Output, String> {
        self.create(HostCreate(CreateRequest::Tmux(TmuxCreate {
            session,
            working_dir,
            command,
            place: TmuxPlace::NewSession(identity),
        })))
        .into_output()
    }

    /// The prepared command started again in the session's dead pane; a live pane is refused.
    #[cfg(unix)]
    pub(crate) fn respawn_dead_pane(
        &self,
        session: &str,
        working_dir: Option<&str>,
        command: &str,
    ) -> Result<Output, String> {
        self.create(HostCreate(CreateRequest::Tmux(TmuxCreate {
            session,
            working_dir,
            command,
            place: TmuxPlace::DeadPane,
        })))
        .into_output()
    }

    /// Preserve the stop owner's keys and raw status/error handling.
    pub fn interrupt_keys(&self, name: &str, keys: &[&str]) -> Result<Output, String> {
        tmux::send_keys(name, keys)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn legacy_has_session_for_test(&self, name: &str) -> bool {
        self.legacy_has_session(name)
    }

    /// Keep the legacy boolean collapse inside the platform compatibility probe.
    pub(crate) fn legacy_has_session(&self, name: &str) -> bool {
        tmux::has_session(name)
    }

    /// Keep the legacy bool probe, including its unbounded list-panes call.
    pub(crate) fn legacy_has_live_pane(&self, name: &str) -> bool {
        tmux::has_live_pane(name)
    }

    pub fn pane_liveness(&self, name: &str) -> tmux::PaneLiveness {
        tmux::pane_liveness(name)
    }

    pub fn pane_current_path(&self, name: &str) -> Option<String> {
        tmux::pane_current_path(name)
    }

    pub fn list_session_names(&self) -> Result<Vec<String>, String> {
        tmux::list_session_names()
    }

    pub(crate) fn capture_raw(&self, session: &str, scroll_back: i32) -> Option<String> {
        tmux::capture_pane(session, scroll_back)
    }

    pub(crate) fn capture_ansi(&self, session: &str, scroll_back: i32) -> Option<String> {
        tmux::capture_pane_with_escapes(session, scroll_back)
    }

    pub(crate) fn capture_bounded(
        &self,
        session: &str,
        scroll_back: i32,
        timeout: std::time::Duration,
    ) -> Option<String> {
        tmux::capture_pane_timeout(session, scroll_back, timeout)
    }

    pub fn kill(&self, name: &str, reason: &str) -> bool {
        tmux::kill_session(name, reason)
    }

    pub fn kill_output(&self, name: &str, reason: &str) -> std::io::Result<Output> {
        tmux::kill_session_output(name, reason)
    }

    pub fn kill_output_timeout(
        &self,
        name: &str,
        reason: &str,
        timeout: std::time::Duration,
    ) -> Result<Output, String> {
        tmux::kill_session_output_timeout(name, reason, timeout)
    }

    /// Raw `send-keys` output, so the caller keeps tmux's exit status and stderr.
    pub(crate) fn send_host_keys(&self, session: &str, keys: &[HostKey]) -> Result<Output, String> {
        self.platform_input(session, InputSource::Inherited, SubmitPayload::Keys(keys))
            .into_output()
    }

    /// Literal text behind the owner content fence; unheld targets run main's command.
    pub(crate) fn send_literal(&self, session: &str, text: &str) -> Result<Output, String> {
        self.platform_input(
            session,
            InputSource::Inherited,
            SubmitPayload::Literal(text),
        )
        .into_output()
    }

    pub(crate) fn paste_buffer(
        &self,
        s: &str,
        buffer: &str,
        delete: bool,
    ) -> Result<Output, String> {
        self.platform_input(
            s,
            InputSource::Inherited,
            SubmitPayload::Paste { buffer, delete },
        )
        .into_output()
    }

    pub fn liveness_within(
        &self,
        session: HostSessionRef<'_>,
        budget: std::time::Duration,
    ) -> HostLiveness {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(injected) = super::test_support::injected_liveness(session) {
            return injected;
        }
        let probe = |name| tmux::pane_liveness_within(name, budget).into();
        session
            .legacy_name()
            .map_or(HostLiveness::ProbeError, probe)
    }
}

impl InteractiveSessionHost for TmuxHost {
    fn kind(&self) -> HostKind {
        HostKind::Tmux
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities {
            idle_cleanup: true,
            send_text: true,
            send_keys: true,
            interrupt: true,
            capture_screen: true,
            current_working_dir: true,
            execution_pid: true,
        }
    }

    fn presence(&self, session: HostSessionRef<'_>) -> HostPresence {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(injected) = super::test_support::injected_presence(session) {
            return injected;
        }
        let probe = |name| tmux::session_presence(name).into();
        session
            .legacy_name()
            .map_or(HostPresence::ProbeFailed, probe)
    }

    // Same probe as the sync `tmux_diagnostics::tmux_session_pane_liveness`.
    fn liveness(&self, session: HostSessionRef<'_>) -> HostLiveness {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(injected) = super::test_support::injected_liveness(session) {
            return injected;
        }
        let probe = |name| self.pane_liveness(name).into();
        session
            .legacy_name()
            .map_or(HostLiveness::ProbeError, probe)
    }

    fn send_text(
        &self,
        session: HostSessionRef<'_>,
        text: &str,
    ) -> Result<HostMutation, HostError> {
        map_output(self.send_literal(session.legacy_name()?, text))
    }

    fn send_keys(
        &self,
        session: HostSessionRef<'_>,
        keys: &[&str],
    ) -> Result<HostMutation, HostError> {
        map_output(tmux::send_keys(session.legacy_name()?, keys))
    }

    fn interrupt(&self, session: HostSessionRef<'_>) -> Result<HostMutation, HostError> {
        map_output(self.interrupt_keys(session.legacy_name()?, &["C-c"]))
    }

    fn capture_screen(
        &self,
        session: HostSessionRef<'_>,
        scroll_back: i32,
    ) -> Result<String, HostError> {
        tmux::capture_pane(session.legacy_name()?, scroll_back)
            .ok_or_else(|| HostError::Transport("tmux capture-pane failed".to_string()))
    }

    fn current_working_dir(
        &self,
        session: HostSessionRef<'_>,
    ) -> Result<Option<PathBuf>, HostError> {
        Ok(self
            .pane_current_path(session.legacy_name()?)
            .map(PathBuf::from))
    }

    fn execution_pid(&self, session: HostSessionRef<'_>) -> Result<Option<u32>, HostError> {
        Ok(tmux::pane_pid(session.legacy_name()?))
    }
}
