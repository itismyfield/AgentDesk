//! The session core an endpoint or a recorded execution names, and the reads every hosted
//! execution answers. A new host is one arm of `core_host`.

use std::path::{Path, PathBuf};

use sqlx::PgPool;

use super::herdr::pane_probe::{HostOs, ProcessOs, start_text};
use super::model::{
    HostError, HostKey, HostKind, HostLiveness, HostMutation, HostPresence, HostSessionRef,
};
use super::traits::InteractiveSessionHost;
use super::{PaneReading, herdr_endpoints};
use crate::config::session_hosts::boot::{local_cores, local_node};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedObservation, HostedRecord, ProcessStamp,
};
use crate::services::claude::herdr_stop_restored::Composer;
use crate::services::herdr_launch::retire::{self, Proof, RetireRefusal, Retired, Scope};

/// The session core of `kind` behind `socket`; `Ok(None)` names a host that is not one.
#[cfg(unix)]
pub fn core_host(
    kind: HostKind,
    socket: &Path,
) -> Result<Option<Box<dyn InteractiveSessionHost>>, String> {
    let socket = socket.to_owned();
    Ok(Some(match kind {
        HostKind::HerdrCore => Box::new(super::herdr_core::HerdrCoreHost::new(socket)),
        HostKind::Rex => {
            let binary = rex_binary(&socket).ok_or("rex is not installed on this node")?;
            Box::new(super::rex::RexHost::new(binary, socket))
        }
        HostKind::Process | HostKind::Herdr => return Ok(None),
    }))
}

#[cfg(not(unix))]
pub fn core_host(_: HostKind, _: &Path) -> Result<Option<Box<dyn InteractiveSessionHost>>, String> {
    Ok(None)
}

#[cfg(any(test, feature = "test-support"))]
static REX_FOR_TEST: std::sync::Mutex<Vec<(PathBuf, PathBuf)>> = std::sync::Mutex::new(Vec::new());

/// The `rex` command a test's server at `socket` answers to.
#[cfg(any(test, feature = "test-support"))]
pub fn use_rex_for_test(socket: PathBuf, binary: PathBuf) {
    let mut fakes = REX_FOR_TEST.lock().unwrap_or_else(|e| e.into_inner());
    fakes.push((socket, binary));
}

#[cfg(unix)]
fn rex_binary(_socket: &Path) -> Option<PathBuf> {
    static REX: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    #[cfg(any(test, feature = "test-support"))]
    if let Some((_, fake)) = (REX_FOR_TEST.lock().unwrap_or_else(|e| e.into_inner()))
        .iter()
        .find(|(socket, _)| socket == _socket)
    {
        return Some(fake.clone());
    }
    if REX.get().is_none()
        && let Some(found) =
            crate::services::platform::binary_resolver::resolve_binary_with_login_shell("rex")
    {
        let _ = REX.set(found.into());
    }
    REX.get().cloned()
}

/// The process a session runs, named as the OS names it now; `None` once the host runs it no more.
pub fn live_process(
    host: &dyn InteractiveSessionHost,
    session: HostSessionRef<'_>,
) -> Result<Option<ProcessStamp>, HostError> {
    match host.liveness(session) {
        HostLiveness::DeadOrAbsent => return Ok(None),
        HostLiveness::ProbeError => return Err(HostError::Transport("no liveness answer".into())),
        HostLiveness::Live => {}
    }
    let unread = || HostError::Protocol("the session's process is unreadable".into());
    let pid = host.execution_pid(session)?.ok_or_else(unread)?;
    let start = HostOs.start(pid).map_err(|_| unread())?;
    Ok(Some(ProcessStamp {
        pid,
        start: start_text(start.identity),
    }))
}

/// One recorded execution on the session core that runs it.
pub struct CoreExecution {
    host: Box<dyn InteractiveSessionHost>,
    handle: String,
    root: Option<ProcessStamp>,
}

impl CoreExecution {
    /// `None` when the record names no session core this node reaches.
    pub fn of(record: &HostedExecution) -> Option<Self> {
        let at = record.location.as_ref()?;
        let kind = HostKind::from_persisted(&at.host)?;
        let here = local_node().as_deref() == Some(at.execution_node.as_str());
        let host = core_host(kind, Path::new(&at.socket_addr)).ok()??;
        here.then(|| Self {
            host,
            handle: at.pane_id.clone(),
            root: (record.expected.as_ref()).map(|expected| expected.root.clone()),
        })
    }

    pub fn host(&self) -> &dyn InteractiveSessionHost {
        self.host.as_ref()
    }

    pub fn session(&self) -> HostSessionRef<'_> {
        HostSessionRef {
            kind: self.host.kind(),
            name: &self.handle,
        }
    }

    /// Whether the recorded process still runs; another one under a reused handle is not it.
    pub fn liveness(&self) -> HostLiveness {
        match live_process(self.host(), self.session()) {
            Ok(Some(process)) => self
                .root
                .as_ref()
                .is_none_or(|root| *root == process)
                .into(),
            Ok(None) => HostLiveness::DeadOrAbsent,
            Err(_) => HostLiveness::ProbeError,
        }
    }

    pub fn gone(&self) -> bool {
        self.liveness() == HostLiveness::DeadOrAbsent
    }

    pub fn presence(&self) -> HostPresence {
        match self.liveness() {
            HostLiveness::Live => HostPresence::Present,
            HostLiveness::DeadOrAbsent => HostPresence::Missing,
            HostLiveness::ProbeError => HostPresence::ProbeFailed,
        }
    }

    pub fn working_dir(&self) -> Option<PathBuf> {
        let cwd = self.host().current_working_dir(self.session());
        cwd.ok().flatten().filter(|_| !self.gone())
    }
}

impl Composer for CoreExecution {
    fn capture(&self) -> Option<String> {
        self.host().capture_screen(self.session(), 80).ok()
    }

    fn clear(&self, count: usize) -> bool {
        let keys = vec![HostKey::Backspace; count];
        let sent = self.host().send_keys(self.session(), &keys);
        sent == Ok(HostMutation::Confirmed)
    }
}

/// The host of the recorded execution and its handle there; every input to a Herdr pane passes its
/// gate. `None` when this node reaches neither.
#[cfg(unix)]
pub fn execution_host(
    record: &HostedExecution,
) -> Option<(Box<dyn InteractiveSessionHost>, String)> {
    let Some(core) = CoreExecution::of(record) else {
        let pane = herdr_endpoints().target(record)?;
        let handle = pane.pane_id().to_owned();
        return Some((Box::new(pane), handle));
    };
    Some((core.host, core.handle))
}

pub fn working_dir(record: &HostedExecution) -> Option<PathBuf> {
    match CoreExecution::of(record) {
        Some(core) => core.working_dir(),
        None => herdr_endpoints().working_dir(record),
    }
}

/// The screen of the recorded execution, for diagnostics.
pub fn capture_execution(
    record: &HostedExecution,
    history_lines: u32,
) -> Option<(&'static str, Result<String, HostError>)> {
    let Some(core) = CoreExecution::of(record) else {
        return herdr_endpoints().capture_execution(record, history_lines);
    };
    let screen = core.host().capture_screen(core.session(), history_lines);
    (core.liveness() == HostLiveness::Live).then(|| (core.host().kind().as_str(), screen))
}

/// The hosts this node runs sessions on; Herdr only while `herdr_on`.
pub fn local_hosts(herdr_on: bool) -> Vec<HostKind> {
    let herdr = (herdr_on && !herdr_endpoints().is_empty()).then_some(HostKind::Herdr);
    let cores = local_cores().into_iter().map(|core| core.host);
    cores.chain(herdr).collect()
}

/// Reads whether `record` runs now: resolved here, read on any thread.
pub fn live_reader(record: &HostedExecution) -> Option<Box<dyn Fn() -> bool + Send>> {
    if let Some(core) = CoreExecution::of(record) {
        return Some(Box::new(move || core.liveness() == HostLiveness::Live));
    }
    let target = herdr_endpoints().target(record)?;
    Some(Box::new(move || target.execution_alive()))
}

pub async fn execution_alive(record: &HostedExecution) -> bool {
    let Some(read) = live_reader(record) else {
        return false;
    };
    tokio::task::spawn_blocking(read).await.unwrap_or(false)
}

/// Reads whether `record` ended on the host that ran it: resolved here, read on any thread.
pub fn end_reader(record: &HostedExecution) -> Option<Box<dyn Fn() -> Proof + Send>> {
    if let Some(core) = CoreExecution::of(record) {
        return Some(Box::new(move || match core.liveness() {
            HostLiveness::DeadOrAbsent => Proof {
                reading: PaneReading::Missing,
                ended: true,
            },
            live => Proof {
                reading: PaneReading::Unreadable(format!("session: {live:?}")),
                ended: false,
            },
        }));
    }
    let view = herdr_endpoints().view(record)?;
    let record = record.clone();
    Some(Box::new(move || {
        let reading = view.read_execution();
        let ended = view.ended(&record, &reading);
        Proof { reading, ended }
    }))
}

/// Reads only the host that ran the observed row's execution; nothing is written.
pub async fn prove(row: &HostedObservation) -> Result<Proof, RetireRefusal> {
    let HostedRecord::Known(record) = &row.record else {
        return Err(RetireRefusal::NoRow("unreadable record"));
    };
    let read = end_reader(record).ok_or(match record.location {
        None => RetireRefusal::Unproven("no recorded pane"),
        Some(_) => RetireRefusal::NoLocalEndpoint,
    })?;
    let read = tokio::task::spawn_blocking(read).await;
    Ok(read.unwrap_or_else(|error| Proof {
        reading: PaneReading::Unreadable(error.to_string()),
        ended: false,
    }))
}

/// Reads only the host that ran it, then retires only that observed row and nonce.
pub async fn retire(
    pool: &PgPool,
    row: &HostedObservation,
    scope: Scope,
) -> Result<Retired, RetireRefusal> {
    let HostedRecord::Known(record) = &row.record else {
        return Err(RetireRefusal::NoRow("unreadable record"));
    };
    let Proof { reading, ended } = prove(row).await?;
    if scope == Scope::Missing && !matches!(reading, PaneReading::Missing) {
        return Err(RetireRefusal::Unproven("pane is not confirmed missing"));
    }
    let retired = retire::on_reading(pool, row, record, &reading, ended).await?;
    if scope == Scope::Missing {
        retire::note_missing(record);
    }
    Ok(retired)
}

#[cfg(unix)]
pub use reader::reader_of;

#[cfg(unix)]
mod reader {
    use std::os::unix::net::UnixStream;

    use super::super::herdr::provenance::socket_peer;
    use super::super::{
        HerdrEndpointId, HerdrExecutionReader, HerdrPaneEvidence, HerdrPaneReading, ServerWitness,
        SocketHerdrReader,
    };
    use super::{CoreExecution, HostLiveness, HostedExecution};

    struct CoreReader {
        endpoint: HerdrEndpointId,
        core: CoreExecution,
        running: HerdrPaneEvidence,
    }

    /// The reader of the stored execution on its own host, `None` when this node reaches none.
    pub fn reader_of(
        record: &HostedExecution,
    ) -> Option<Box<dyn HerdrExecutionReader + Send + Sync>> {
        let Some(core) = CoreExecution::of(record) else {
            return Some(Box::new(SocketHerdrReader::of(record)?));
        };
        let expected = record.expected.as_ref()?;
        Some(Box::new(CoreReader {
            endpoint: HerdrEndpointId::of(record.location.as_ref()?),
            core,
            running: HerdrPaneEvidence {
                binding_nonce: Some(expected.binding_nonce.clone()),
                root: Some(expected.root.clone()),
                provider_process: Some(expected.provider_process.clone()),
                agent_session_id: None,
            },
        }))
    }

    impl HerdrExecutionReader for CoreReader {
        fn endpoint(&self) -> Option<&HerdrEndpointId> {
            Some(&self.endpoint)
        }

        fn read_pane(&self, handle: &str) -> HerdrPaneReading {
            if handle != self.core.session().name {
                return HerdrPaneReading::Unreadable("not the recorded session".into());
            }
            match self.core.liveness() {
                HostLiveness::Live => HerdrPaneReading::Present(self.running.clone()),
                HostLiveness::DeadOrAbsent => HerdrPaneReading::Missing,
                HostLiveness::ProbeError => {
                    HerdrPaneReading::Unreadable("the session core did not answer".into())
                }
            }
        }

        fn read_pane_with_peer(&self, handle: &str) -> (HerdrPaneReading, Option<ServerWitness>) {
            let socket = std::path::PathBuf::from(&self.endpoint.socket_addr);
            let peer = UnixStream::connect(&socket)
                .ok()
                .and_then(|stream| socket_peer(&stream).ok())
                .map(|(pid, start)| ServerWitness {
                    socket,
                    pid,
                    start: start.identity,
                });
            (self.read_pane(handle), peer)
        }
    }
}
