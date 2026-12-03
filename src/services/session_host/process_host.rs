use std::path::PathBuf;

use super::model::{
    HostCapabilities, HostError, HostKind, HostLiveness, HostMutation, HostPresence, HostRefusal,
    HostSessionRef,
};
use super::traits::InteractiveSessionHost;
use crate::services::session_backend;

/// Observation and text input over the in-process session registry. Cancel,
/// stop and teardown keep their provider/child-pid aware owners.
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
        HostCapabilities {
            send_text: true,
            execution_pid: true,
            ..HostCapabilities::default()
        }
    }

    // The registry is local memory: only a non-registry ref reads as ProbeFailed.
    fn presence(&self, session: HostSessionRef<'_>) -> HostPresence {
        let Ok(name) = session.legacy_name() else {
            return HostPresence::ProbeFailed;
        };
        if session_backend::process_session_pid(name).is_some() {
            HostPresence::Present
        } else {
            HostPresence::Missing
        }
    }

    fn liveness(&self, session: HostSessionRef<'_>) -> HostLiveness {
        let Ok(name) = session.legacy_name() else {
            return HostLiveness::ProbeError;
        };
        if session_backend::process_session_is_alive(name) {
            HostLiveness::Live
        } else {
            HostLiveness::DeadOrAbsent
        }
    }

    fn send_text(
        &self,
        session: HostSessionRef<'_>,
        text: &str,
    ) -> Result<HostMutation, HostError> {
        session_backend::send_process_session_input(session.legacy_name()?, text, None)
            .map(|()| HostMutation::Confirmed)
            .map_err(HostError::Transport)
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
        Ok(session_backend::process_session_pid(session.legacy_name()?))
    }
}
