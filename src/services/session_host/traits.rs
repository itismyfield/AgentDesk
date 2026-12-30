use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::model::{
    CreateError, CreateSpec, CreatedSession, HostCapabilities, HostError, HostKey, HostKind,
    HostLiveness, HostMutation, HostOscEvent, HostRefusal, HostResumeObservation, HostSessionRef,
    HostStatusObservation, InterruptOutcome, Osc7501Record, SubmitAck, TerminateOutcome,
};

pub trait HostOscEventStream: Send {
    fn next_event(&mut self, deadline: Instant) -> Result<Option<HostOscEvent>, HostError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionProcesses {
    pub root: u32,
    pub foreground: Option<u32>,
    pub cwd: Option<PathBuf>,
    pub status: Option<Osc7501Record>,
}

impl SessionProcesses {
    #[cfg(unix)]
    pub(super) fn of(
        root: &serde_json::Value,
        foreground: &serde_json::Value,
        status: Option<Osc7501Record>,
    ) -> Result<Self, HostError> {
        let pid = |process: &serde_json::Value| process["pid"].as_u64()?.try_into().ok();
        Ok(Self {
            root: pid(root).ok_or_else(|| HostError::Protocol("unreadable session pid".into()))?,
            cwd: foreground["cwd"]
                .as_str()
                .or_else(|| root["cwd"].as_str())
                .map(PathBuf::from),
            status,
            foreground: pid(foreground),
        })
    }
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
    fn liveness(&self, session: HostSessionRef<'_>) -> HostLiveness {
        match self.processes(session) {
            Ok(now) => now.is_some().into(),
            Err(_) => HostLiveness::ProbeError,
        }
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
        use super::{RestoreUnverified, ServerWitness};
        use crate::utils::process_image::provenance;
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

    fn codex_stop_input(
        &self,
        _session: HostSessionRef<'_>,
        _wait: Duration,
    ) -> Result<HostMutation, HostError> {
        Err(HostError::Unsupported(self.kind(), "codex_stop_input"))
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

    fn observe_status(&self, session: HostSessionRef<'_>) -> HostStatusObservation {
        match self.snapshot(session, Some(Instant::now())) {
            Ok(Some(now)) => now.status.map_or(
                HostStatusObservation::Silent,
                HostStatusObservation::Reported,
            ),
            Ok(None) => HostStatusObservation::Exited,
            Err(error) => HostStatusObservation::Unavailable(error),
        }
    }

    fn visible_screen(&self, _session: HostSessionRef<'_>) -> Result<Option<String>, HostError> {
        Ok(None)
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

    fn current_working_dir(
        &self,
        session: HostSessionRef<'_>,
    ) -> Result<Option<PathBuf>, HostError> {
        Ok(self.processes(session)?.and_then(|now| now.cwd))
    }
    fn snapshot(
        &self,
        _session: HostSessionRef<'_>,
        _tick: Option<Instant>,
    ) -> Result<Option<SessionProcesses>, HostError> {
        Err(HostError::Unsupported(self.kind(), "snapshot"))
    }
    fn processes(
        &self,
        session: HostSessionRef<'_>,
    ) -> Result<Option<SessionProcesses>, HostError> {
        self.snapshot(session, None)
    }
    fn execution_pid(&self, session: HostSessionRef<'_>) -> Result<Option<u32>, HostError> {
        Ok(self.processes(session)?.map(|now| now.root))
    }
}
