use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::model::{
    CreateError, CreateSpec, CreatedSession, HostCapabilities, HostError, HostKey, HostKind,
    HostLiveness, HostMutation, HostOscEvent, HostPresence, HostRefusal, HostResumeObservation,
    HostSessionRef, HostStatusObservation, InterruptOutcome, SettingApplied, SettingRequest,
    SubmitAck, TerminateOutcome, TerminateRequest,
};

/// Events of one session. `Ok(None)` follows only an exit the host confirmed; `Timeout` says
/// nothing came before `deadline`; a broken transport is another `Err`, never an exit.
pub trait HostOscEventStream: Send {
    fn next_event(&mut self, deadline: Instant) -> Result<Option<HostOscEvent>, HostError>;
}

/// One host's operations on interactive sessions. Synchronous: callers keep their own
/// `spawn_blocking`, timeouts and fallback values. An operation a host does not have answers
/// `Unsupported` here, so no caller asks which host it is.
pub trait InteractiveSessionHost: Send + Sync {
    fn kind(&self) -> HostKind;
    fn presence(&self, session: HostSessionRef<'_>) -> HostPresence;
    fn liveness(&self, session: HostSessionRef<'_>) -> HostLiveness;

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities::default()
    }

    fn create(&self, _spec: &CreateSpec<'_>) -> Result<CreatedSession, CreateError> {
        Err(CreateError::Unsupported)
    }

    /// The session an unanswered create of the same spec left behind, if exactly one exists. An
    /// empty `argv` only looks for it and creates nothing.
    fn find_by_idempotency_key(
        &self,
        _spec: &CreateSpec<'_>,
    ) -> Result<Option<CreatedSession>, HostError> {
        Err(HostError::Unsupported(
            self.kind(),
            "find_by_idempotency_key",
        ))
    }

    /// Pastes `text` and presses Enter, also while the session is busy or blocked. An `Err`
    /// proves nothing was typed.
    fn submit_input(
        &self,
        _session: HostSessionRef<'_>,
        _text: &str,
    ) -> Result<SubmitAck, HostError> {
        Err(HostError::Unsupported(self.kind(), "submit_input"))
    }

    fn send_keys(
        &self,
        _session: HostSessionRef<'_>,
        _keys: &[HostKey],
    ) -> Result<HostMutation, HostError> {
        Ok(HostMutation::Refused(HostRefusal::Unsupported {
            kind: self.kind(),
            op: "send_keys",
        }))
    }

    fn interrupt(
        &self,
        _session: HostSessionRef<'_>,
        _timeout: Duration,
    ) -> Result<InterruptOutcome, HostError> {
        Err(HostError::Unsupported(self.kind(), "interrupt"))
    }

    fn terminate(
        &self,
        _session: HostSessionRef<'_>,
        _request: &TerminateRequest<'_>,
    ) -> Result<TerminateOutcome, HostError> {
        Err(HostError::Unsupported(self.kind(), "terminate"))
    }

    /// Gives the running session a provider setting. `Unsupported`: it keeps its launch settings,
    /// and only the next session starts with a saved one.
    fn apply_setting(
        &self,
        _session: HostSessionRef<'_>,
        _request: &SettingRequest<'_>,
    ) -> Result<SettingApplied, HostError> {
        Err(HostError::Unsupported(self.kind(), "apply_setting"))
    }

    fn observe_status(&self, _session: HostSessionRef<'_>) -> HostStatusObservation {
        HostStatusObservation::Unsupported
    }

    fn observe_resume_command(&self, _session: HostSessionRef<'_>) -> HostResumeObservation {
        HostResumeObservation::Unsupported
    }

    fn subscribe_osc_events(
        &self,
        _session: HostSessionRef<'_>,
    ) -> Result<Box<dyn HostOscEventStream>, HostError> {
        Err(HostError::Unsupported(self.kind(), "subscribe_osc_events"))
    }

    /// Diagnostics and the user's own screen view; never a source of session state.
    fn capture_screen(
        &self,
        _session: HostSessionRef<'_>,
        _history_lines: u32,
    ) -> Result<String, HostError> {
        Err(HostError::Unsupported(self.kind(), "capture_screen"))
    }

    fn current_working_dir(
        &self,
        _session: HostSessionRef<'_>,
    ) -> Result<Option<PathBuf>, HostError> {
        Err(HostError::Unsupported(self.kind(), "current_working_dir"))
    }

    fn execution_pid(&self, _session: HostSessionRef<'_>) -> Result<Option<u32>, HostError> {
        Err(HostError::Unsupported(self.kind(), "execution_pid"))
    }
}
