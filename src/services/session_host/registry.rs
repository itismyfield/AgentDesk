//! The session core an endpoint or a recorded execution names, and the reads every hosted
//! execution answers. A new host is one arm of `core_host`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sqlx::PgPool;

use super::herdr::pane_probe::{HostOs, ProcessOs, start_text};
use super::herdr_gate::{admit_recorded, close_recorded};
use super::model::{
    HostError, HostKey, HostKind, HostLiveness, HostMutation, HostPresence, HostRefusal,
    HostSessionRef, HostStatusObservation, Osc7501State, SubmitAck, TerminateOutcome,
    TerminateRequest,
};
use super::traits::InteractiveSessionHost;
#[cfg(unix)]
use super::{
    HerdrEndpointId, HerdrExecutionReader, HerdrPaneEvidence, HerdrPaneReading, ServerWitness,
    SocketHerdrReader,
};
use super::{HerdrGateRefusal, PaneReading, TerminationFence, herdr_endpoints};
use crate::config::session_hosts::boot::{local_cores, local_node};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedObservation, HostedRecord, ProcessStamp,
};
use crate::services::claude::herdr_stop_restored::Composer;
use crate::services::herdr_launch::retire::{self, Proof, RetireRefusal, Retired, Scope};
use crate::services::tui_input::writer_lease;

const EXIT_WAIT: Duration = Duration::from_secs(5);
const EXIT_POLL: Duration = Duration::from_millis(50);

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
    at: HostedLocation,
    nonce: String,
    root: Option<ProcessStamp>,
}

/// Why an execution did not end; only `Refused` proves it was left as it was.
#[derive(Debug)]
pub enum NotEnded {
    Refused(String),
    StillRuns,
    Unanswered,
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
            at: at.clone(),
            nonce: record.execution_nonce.clone(),
            root: (record.expected.as_ref()).map(|expected| expected.root.clone()),
        })
    }

    pub fn host(&self) -> &dyn InteractiveSessionHost {
        self.host.as_ref()
    }

    pub fn session(&self) -> HostSessionRef<'_> {
        HostSessionRef {
            kind: self.host.kind(),
            name: &self.at.pane_id,
        }
    }

    /// The one writer lane of this session, as an input's owner names it.
    pub fn writer(&self) -> String {
        format!("{}#{}", self.at.socket_addr, self.at.pane_id)
    }

    /// Pastes `text` and presses Enter once, for the owner that holds this session and while no
    /// close of it can start. A refusal proves that nothing was typed.
    pub fn submit(&self, text: &str) -> Result<SubmitAck, HostError> {
        let kind = self.host.kind().as_str();
        let send = || Ok(self.host.submit_input(self.session(), text));
        let owned = || writer_lease::content(kind, &self.writer(), send);
        let refused = |why| SubmitAck {
            mutation: HostMutation::Refused(HostRefusal::Precondition(why)),
            turn: None,
            started: None,
        };
        match admit_recorded(&self.at, &self.nonce, owned) {
            Ok(Ok(sent)) => sent,
            Ok(Err(why)) => Ok(refused(why)),
            Err(why) => Ok(refused(format!("{why:?}"))),
        }
    }

    /// Presses `keys` while no close of this session can start.
    pub fn press(&self, keys: &[HostKey]) -> Result<HostMutation, HostError> {
        let send = || self.host.send_keys(self.session(), keys);
        admit_recorded(&self.at, &self.nonce, send).unwrap_or_else(|why| {
            let why = HostRefusal::Precondition(format!("{why:?}"));
            Ok(HostMutation::Refused(why))
        })
    }

    /// Shuts out every input, so the execution can be ended.
    pub fn fence(&self) -> Result<TerminationFence, HerdrGateRefusal> {
        close_recorded(&self.at, &self.nonce)
    }

    /// Shuts out every input and ends the session; one left as it was takes input again.
    pub fn close(&self) -> Result<(), NotEnded> {
        let fence = self
            .fence()
            .map_err(|why| NotEnded::Refused(format!("{why:?}")))?;
        self.end().inspect_err(|why| {
            if matches!(why, NotEnded::Refused(_)) {
                fence.reopen();
            }
        })
    }

    /// Ends the session and waits until its process is gone.
    pub fn end(&self) -> Result<(), NotEnded> {
        match self.liveness() {
            HostLiveness::DeadOrAbsent => return Ok(()),
            HostLiveness::ProbeError => {
                return Err(NotEnded::Refused("session host did not answer".into()));
            }
            HostLiveness::Live => {}
        }
        let request = TerminateRequest {
            reason: "execution ended by AgentDesk",
            cleanup_record: true,
        };
        match self.host.terminate(self.session(), &request) {
            Ok(TerminateOutcome::Refused(why)) => {
                return Err(NotEnded::Refused(format!("{why:?}")));
            }
            Err(error) => return Err(NotEnded::Refused(format!("{error:?}"))),
            Ok(_) => {}
        }
        let deadline = Instant::now() + EXIT_WAIT;
        loop {
            match self.liveness() {
                HostLiveness::DeadOrAbsent => return Ok(()),
                _ if Instant::now() < deadline => std::thread::sleep(EXIT_POLL),
                HostLiveness::Live => return Err(NotEnded::StillRuns),
                HostLiveness::ProbeError => return Err(NotEnded::Unanswered),
            }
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

    /// Whether the program itself says that no turn runs and no question is open.
    pub fn at_rest(&self) -> bool {
        matches!(self.host().observe_status(self.session()),
            HostStatusObservation::Reported(now)
                if !matches!(now.state, Osc7501State::Working | Osc7501State::Blocked))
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
        self.press(&vec![HostKey::Backspace; count]) == Ok(HostMutation::Confirmed)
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
    Some((core.host, core.at.pane_id))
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
struct CoreReader {
    endpoint: HerdrEndpointId,
    core: CoreExecution,
    running: HerdrPaneEvidence,
}

/// The reader of the stored execution on its own host, `None` when this node reaches none.
#[cfg(unix)]
pub fn reader_of(record: &HostedExecution) -> Option<Box<dyn HerdrExecutionReader + Send + Sync>> {
    let Some(core) = CoreExecution::of(record) else {
        return Some(Box::new(SocketHerdrReader::of(record)?));
    };
    let expected = record.expected.as_ref()?;
    Some(Box::new(CoreReader {
        endpoint: HerdrEndpointId::of(&core.at),
        core,
        running: HerdrPaneEvidence {
            binding_nonce: Some(expected.binding_nonce.clone()),
            root: Some(expected.root.clone()),
            provider_process: Some(expected.provider_process.clone()),
            agent_session_id: None,
        },
    }))
}

#[cfg(unix)]
impl HerdrExecutionReader for CoreReader {
    fn endpoint(&self) -> Option<&HerdrEndpointId> {
        Some(&self.endpoint)
    }

    fn read_pane(&self, handle: &str) -> HerdrPaneReading {
        if handle != self.core.at.pane_id {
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
        let socket = PathBuf::from(&self.endpoint.socket_addr);
        let peer = std::os::unix::net::UnixStream::connect(&socket)
            .ok()
            .and_then(|stream| super::herdr::provenance::socket_peer(&stream).ok())
            .map(|(pid, start)| ServerWitness {
                socket,
                pid,
                start: start.identity,
            });
        (self.read_pane(handle), peer)
    }
}

#[cfg(all(test, unix))]
#[path = "registry_tests.rs"]
mod tests;
