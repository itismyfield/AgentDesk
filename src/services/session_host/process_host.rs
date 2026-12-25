use std::path::PathBuf;

use super::model::{
    HostCapabilities, HostError, HostKind, HostLiveness, HostMutation, HostPresence, HostRefusal,
    HostSessionRef,
};
use super::traits::InteractiveSessionHost;
pub(crate) struct ProcessHost;

fn refused(op: &'static str) -> Result<HostMutation, HostError> {
    Ok(HostMutation::Refused(HostRefusal::Unsupported {
        kind: HostKind::Process,
        op,
    }))
}

impl InteractiveSessionHost for ProcessHost {
    fn kind(&self) -> HostKind {
        HostKind::Process
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities::default()
    }

    fn presence(&self, session: HostSessionRef<'_>) -> HostPresence {
        match session.legacy_name() {
            Ok(_) => HostPresence::Missing,
            Err(_) => HostPresence::ProbeFailed,
        }
    }

    fn liveness(&self, session: HostSessionRef<'_>) -> HostLiveness {
        match session.legacy_name() {
            Ok(_) => HostLiveness::DeadOrAbsent,
            Err(_) => HostLiveness::ProbeError,
        }
    }

    fn send_text(
        &self,
        session: HostSessionRef<'_>,
        _text: &str,
    ) -> Result<HostMutation, HostError> {
        let name = session.legacy_name()?;
        Err(HostError::Transport(format!(
            "No process handle found for session {name}"
        )))
    }

    fn send_keys(
        &self,
        _session: HostSessionRef<'_>,
        _keys: &[&str],
    ) -> Result<HostMutation, HostError> {
        refused("send_keys")
    }

    fn interrupt(&self, _session: HostSessionRef<'_>) -> Result<HostMutation, HostError> {
        refused("interrupt")
    }

    fn capture_screen(
        &self,
        _session: HostSessionRef<'_>,
        _scroll_back: i32,
    ) -> Result<String, HostError> {
        Err(HostError::Unsupported(HostKind::Process, "capture_screen"))
    }

    fn current_working_dir(
        &self,
        _session: HostSessionRef<'_>,
    ) -> Result<Option<PathBuf>, HostError> {
        Ok(None)
    }

    fn execution_pid(&self, session: HostSessionRef<'_>) -> Result<Option<u32>, HostError> {
        session.legacy_name()?;
        Ok(None)
    }
}
