use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::model::{
    CreateError, CreateSpec, CreatedSession, HostCapabilities, HostError, HostKey, HostKind,
    HostLiveness, HostMutation, HostOscEvent, HostPresence, HostRefusal, HostResumeObservation,
    HostSessionRef, HostStatusObservation, InterruptOutcome, SubmitAck, TerminateOutcome,
};

pub trait HostOscEventStream: Send {
    fn next_event(&mut self, deadline: Instant) -> Result<Option<HostOscEvent>, HostError>;
}

pub(super) type Captured = (&'static str, Result<String, HostError>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionProcesses {
    pub root: u32,
    pub foreground: Option<u32>,
}

impl SessionProcesses {
    #[cfg(unix)]
    pub(super) fn of(root: &serde_json::Value, foreground: &serde_json::Value) -> Option<Self> {
        let pid = |process: &serde_json::Value| process["pid"].as_u64()?.try_into().ok();
        Some(Self {
            root: pid(root)?,
            foreground: pid(foreground),
        })
    }
}

pub trait RecordedExecution: Send {
    #[cfg(unix)]
    fn retired_ended(&self) -> bool;
    fn working_dir(&self) -> Option<PathBuf>;
    fn presence(&self) -> Option<HostPresence>;
    fn kept_dir(&self) -> Option<Option<PathBuf>>;
    #[cfg(unix)]
    fn keeps_turn_target(&self) -> bool;
    fn capture(&self, history_lines: u32) -> Option<Captured>;
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "state", content = "error", rename_all = "snake_case")]
pub enum CoreEngineUsability {
    Absent,
    Usable,
    Unanswered(String),
}

#[cfg(unix)]
pub struct ServerProbe<'a>(pub HostKind, pub Option<&'a std::path::Path>);

pub trait InteractiveSessionHost: Send + Sync {
    fn kind(&self) -> HostKind;
    fn liveness(&self, session: HostSessionRef<'_>) -> HostLiveness;

    fn presence(&self, session: HostSessionRef<'_>) -> HostPresence {
        self.liveness(session).into()
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities::default()
    }

    #[cfg(unix)]
    fn socket(&self) -> Option<&std::path::Path>;

    #[cfg(unix)]
    fn list_response(&self, wait: Duration) -> CoreEngineUsability {
        ServerProbe(self.kind(), self.socket()).list_response(wait)
    }

    #[cfg(unix)]
    fn reachable(&self) -> futures::future::BoxFuture<'_, bool> {
        Box::pin(async {
            let Some(path) = self.socket() else {
                return false;
            };
            let connect = tokio::net::UnixStream::connect(path);
            let wait = Duration::from_millis(500);
            matches!(tokio::time::timeout(wait, connect).await, Ok(Ok(_)))
        })
    }

    #[cfg(unix)]
    fn server_witness(&self) -> super::hosted::contract::Witnessed {
        use super::{RestoreUnverified, ServerWitness, hosted::provenance};
        let socket = self.socket().ok_or(RestoreUnverified::NoPeer)?;
        let stream = std::os::unix::net::UnixStream::connect(socket)
            .map_err(|_| RestoreUnverified::NoPeer)?;
        let (pid, start) = provenance::socket_peer(&stream)?;
        Ok(ServerWitness {
            socket: socket.to_owned(),
            pid,
            start: start.identity,
        })
    }

    fn answers(&self) -> Result<(), HostError> {
        Err(HostError::Unsupported(self.kind(), "answers"))
    }

    fn create(&self, _spec: &CreateSpec<'_>) -> Result<CreatedSession, CreateError> {
        Err(CreateError::Unsupported)
    }

    fn find_by_idempotency_key(&self, _key: &str) -> Result<Option<CreatedSession>, HostError> {
        Err(HostError::Unsupported(
            self.kind(),
            "find_by_idempotency_key",
        ))
    }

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

    fn terminate(&self, _session: HostSessionRef<'_>) -> Result<TerminateOutcome, HostError> {
        Err(HostError::Unsupported(self.kind(), "terminate"))
    }

    fn terminate_idle(
        &self,
        session: HostSessionRef<'_>,
        key: &str,
    ) -> Result<TerminateOutcome, HostError> {
        match self.find_by_idempotency_key(key)? {
            Some(found) if found.handle == session.name => self.terminate(session),
            _ => Ok(TerminateOutcome::Refused(HostRefusal::TargetMissing)),
        }
    }

    fn left_idle(&self, _session: HostSessionRef<'_>, _key: &str) -> Result<bool, HostError> {
        Ok(false)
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

    fn sessions(&self) -> Result<Vec<String>, HostError> {
        Err(HostError::Unsupported(self.kind(), "sessions"))
    }

    fn processes(
        &self,
        _session: HostSessionRef<'_>,
    ) -> Result<Option<SessionProcesses>, HostError> {
        Err(HostError::Unsupported(self.kind(), "processes"))
    }

    fn execution_pid(&self, session: HostSessionRef<'_>) -> Result<Option<u32>, HostError> {
        Ok(self.processes(session)?.map(|now| now.root))
    }
}
