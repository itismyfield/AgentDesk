use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sqlx::PgPool;

use super::herdr::pane_probe::{HostOs, ProcessOs, start_text};
use super::herdr_gate::{HerdrTarget, admit_recorded, close_recorded};
#[cfg(unix)]
use super::herdr_registry::recorded_view;
use super::herdr_registry::{HerdrExecution, recorded_target, serves_herdr};
use super::model::{
    HostError, HostKey, HostKind, HostLiveness, HostMutation, HostPresence, HostRefusal,
    HostSessionRef, InterruptOutcome, SubmitAck, TerminateOutcome,
};
use super::traits::{Captured, InteractiveSessionHost, RecordedExecution};
use super::turn_switch::herdr_turn_switched_on_for;
#[cfg(unix)]
use super::{
    HerdrEndpointId, HerdrExecutionReader, HerdrPaneEvidence, HerdrPaneReading, ServerWitness,
    SocketHerdrReader,
};
use super::{HerdrGateRefusal, PaneProvider, PaneReading, TerminationFence};
use crate::config::session_hosts::boot::{local_cores, local_node};
use crate::db::dispatched_sessions::hosted_execution::{
    ExpectedExecution, HostedExecution, HostedLocation, HostedObservation, HostedRecord,
    ProcessStamp,
};
#[cfg(unix)]
use crate::services::herdr_launch::retire::{self, Proof, RetireRefusal, Retired, Scope};
use crate::services::provider::ProviderKind;
use crate::services::tui_input::writer_lease;

const EXIT_WAIT: Duration = Duration::from_secs(5);
const EXIT_POLL: Duration = Duration::from_millis(50);
const INTERRUPT_WAIT: Duration = Duration::from_secs(5);

type Opened = Result<Option<Box<dyn InteractiveSessionHost>>, String>;

struct Registered {
    kind: HostKind,
    #[cfg(unix)]
    default_socket: Option<fn() -> Option<PathBuf>>,
    open: fn(&Path) -> Opened,
    takes_turns: fn(&ProviderKind) -> bool,
    input_waits_for_still_screen: bool,
}

const HOSTS: [Registered; 3] = [
    Registered {
        kind: HostKind::Herdr,
        #[cfg(unix)]
        default_socket: None,
        open: |_| Ok(None),
        takes_turns: herdr_turn_switched_on_for,
        input_waits_for_still_screen: false,
    },
    Registered {
        kind: HostKind::HerdrCore,
        #[cfg(unix)]
        default_socket: Some(hc_socket),
        open: herdr_core,
        takes_turns: |_| true,
        input_waits_for_still_screen: true,
    },
    Registered {
        kind: HostKind::Rex,
        #[cfg(unix)]
        default_socket: Some(rex_socket),
        open: rex,
        takes_turns: |_| true,
        input_waits_for_still_screen: false,
    },
];

fn registered(kind: HostKind) -> Option<&'static Registered> {
    HOSTS.iter().find(|host| host.kind == kind)
}

pub fn hosted_kinds() -> impl Iterator<Item = HostKind> {
    HOSTS.iter().map(|host| host.kind)
}

pub fn takes_turns(kind: HostKind, provider: &ProviderKind) -> bool {
    registered(kind).is_some_and(|host| (host.takes_turns)(provider))
}

pub fn input_waits_for_still_screen(kind: HostKind) -> bool {
    registered(kind).is_some_and(|host| host.input_waits_for_still_screen)
}

pub fn core_host(kind: HostKind, socket: &Path) -> Opened {
    registered(kind).map_or(Ok(None), |host| (host.open)(socket))
}

#[cfg(unix)]
fn herdr_core(socket: &Path) -> Opened {
    let hc = |socket: &Path| core_binary("hc", socket);
    let host = super::herdr_core::HerdrCoreHost::new(socket.to_owned(), hc);
    Ok(Some(Box::new(host)))
}

#[cfg(unix)]
fn rex(socket: &Path) -> Opened {
    let binary = core_binary("rex", socket).ok_or("rex is not installed on this node")?;
    let host = super::rex::RexHost::new(binary, socket.to_owned());
    Ok(Some(Box::new(host)))
}

#[cfg(not(unix))]
fn herdr_core(_: &Path) -> Opened {
    Ok(None)
}

#[cfg(not(unix))]
fn rex(_: &Path) -> Opened {
    Ok(None)
}

#[cfg(any(test, feature = "test-support"))]
static BINARIES_FOR_TEST: std::sync::Mutex<Vec<(PathBuf, PathBuf)>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(any(test, feature = "test-support"))]
pub fn use_core_binary_for_test(socket: PathBuf, binary: PathBuf) {
    let mut fakes = BINARIES_FOR_TEST.lock().unwrap_or_else(|e| e.into_inner());
    fakes.push((socket, binary));
}

#[cfg(any(test, feature = "test-support"))]
fn fake_binary(socket: &Path) -> Option<PathBuf> {
    let fakes = BINARIES_FOR_TEST.lock().unwrap_or_else(|e| e.into_inner());
    let fake = fakes.iter().find(|(at, _)| at == socket);
    fake.map(|(_, binary)| binary.clone())
}

#[cfg(unix)]
fn core_binary(name: &str, _socket: &Path) -> Option<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    let fake = fake_binary(_socket)?;
    #[cfg(any(test, feature = "test-support"))]
    let name = fake.to_str()?;
    crate::services::platform::binary_resolver::resolve_binary_with_login_shell(name)
        .map(PathBuf::from)
}

#[cfg(unix)]
pub fn onboarding_core() -> Option<(HostKind, PathBuf)> {
    let mut installed = HOSTS.iter().filter_map(|host| {
        let socket = (host.default_socket?)().filter(|path| path.is_absolute());
        core_binary(
            host.kind.label(),
            socket.as_deref().unwrap_or(Path::new("")),
        )?;
        Some((host.kind, socket))
    });
    let (kind, socket) = installed.next()?;
    if installed.next().is_some() {
        return None;
    }
    Some((kind, socket?))
}

#[cfg(not(unix))]
pub fn onboarding_core() -> Option<(HostKind, PathBuf)> {
    None
}

#[cfg(unix)]
fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key).map(PathBuf::from)
}

#[cfg(unix)]
fn xdg_home(key: &str, fallback: &str) -> Option<PathBuf> {
    env_path(key).or_else(|| dirs::home_dir().map(|home| home.join(fallback)))
}

#[cfg(unix)]
fn xdg_runtime() -> Option<PathBuf> {
    env_path("XDG_RUNTIME_DIR").or_else(|| {
        let path = PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() }));
        path.is_dir().then_some(path)
    })
}

#[cfg(unix)]
fn hc_socket() -> Option<PathBuf> {
    if let Some(socket) = env_path("HC_SOCKET") {
        return Some(socket);
    }
    let config = xdg_home("XDG_CONFIG_HOME", ".config")?.join("herdr-core/config.toml");
    match std::fs::read_to_string(config) {
        Ok(text) => {
            let config = text.parse::<toml_edit::DocumentMut>().ok()?;
            if let Some(socket) = config.get("socket") {
                return Some(socket.as_str()?.into());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }
    let session = std::env::var("HC_SESSION").unwrap_or_else(|_| "default".into());
    if session.is_empty() || session.contains('/') || matches!(session.as_str(), "." | "..") {
        return None;
    }
    let dir = xdg_runtime()
        .map(|dir| dir.join("herdr-core"))
        .or_else(|| {
            xdg_home("XDG_STATE_HOME", ".local/state")
                .map(|dir| dir.join("herdr-core").join(&session))
        })?;
    Some(dir.join(format!("{session}.sock")))
}

#[cfg(unix)]
fn rex_socket() -> Option<PathBuf> {
    if let Some(server) = env_path("REX_SERVER") {
        if server.is_absolute() {
            return Some(server);
        }
        let path = server.to_str()?.strip_prefix("unix://")?;
        return url::Url::parse(&format!("file://{path}"))
            .ok()?
            .to_file_path()
            .ok();
    }
    let dir = env_path("REX_RUNTIME_DIR")
        .or_else(|| xdg_runtime().map(|dir| dir.join("rex")))
        .or_else(|| {
            if cfg!(target_os = "macos") {
                dirs::data_dir().map(|dir| dir.join("rex"))
            } else {
                xdg_home("XDG_STATE_HOME", ".local/state").map(|dir| dir.join("rex/run"))
            }
        })?;
    Some(dir.join("server.sock"))
}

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

pub struct CoreExecution {
    host: Box<dyn InteractiveSessionHost>,
    at: HostedLocation,
    nonce: String,
    expected: ExpectedExecution,
}

pub fn recorded(record: &HostedExecution) -> Box<dyn RecordedExecution> {
    match CoreExecution::of(record) {
        Some(core) => Box::new(core),
        None => Box::new(HerdrExecution::of(record)),
    }
}

#[cfg(unix)]
pub async fn retired_ended(record: &HostedExecution) -> bool {
    let execution = recorded(record);
    let ended = tokio::task::spawn_blocking(move || execution.retired_ended()).await;
    ended.unwrap_or(false)
}

#[derive(Debug)]
pub enum NotEnded {
    Refused(String),
    StillRuns,
    Unanswered,
}

pub fn end_session(
    host: &dyn InteractiveSessionHost,
    session: HostSessionRef<'_>,
    liveness: &dyn Fn() -> HostLiveness,
) -> Result<(), NotEnded> {
    match liveness() {
        HostLiveness::DeadOrAbsent => return Ok(()),
        HostLiveness::ProbeError => {
            return Err(NotEnded::Refused("session host did not answer".into()));
        }
        HostLiveness::Live => {}
    }
    match host.terminate(session) {
        Ok(TerminateOutcome::Refused(why)) => {
            return Err(NotEnded::Refused(format!("{why:?}")));
        }
        Err(error) => return Err(NotEnded::Refused(format!("{error:?}"))),
        Ok(_) => {}
    }
    let deadline = Instant::now() + EXIT_WAIT;
    loop {
        match liveness() {
            HostLiveness::DeadOrAbsent => return Ok(()),
            _ if Instant::now() < deadline => std::thread::sleep(EXIT_POLL),
            HostLiveness::Live => return Err(NotEnded::StillRuns),
            HostLiveness::ProbeError => return Err(NotEnded::Unanswered),
        }
    }
}

impl CoreExecution {
    pub fn of(record: &HostedExecution) -> Option<Self> {
        let (at, expected) = record.location.as_ref().zip(record.expected.as_ref())?;
        let kind = HostKind::from_persisted(&at.host)?;
        let here = local_node().as_deref() == Some(at.execution_node.as_str());
        let host = core_host(kind, Path::new(&at.socket_addr)).ok()??;
        here.then(|| Self {
            host,
            at: at.clone(),
            nonce: record.execution_nonce.clone(),
            expected: expected.clone(),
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

    pub fn execution_nonce(&self) -> &str {
        &self.nonce
    }

    pub fn writer(&self) -> String {
        format!("{}#{}", self.at.socket_addr, self.at.pane_id)
    }

    fn admitted<R>(&self, send: impl FnOnce() -> R) -> Result<R, HostRefusal> {
        let live = || (self.liveness() == HostLiveness::Live).then(send);
        let why = match admit_recorded(&self.at, &self.nonce, live) {
            Ok(Some(sent)) => return Ok(sent),
            Ok(None) => "the recorded process is not confirmed".into(),
            Err(why) => format!("{why:?}"),
        };
        Err(HostRefusal::Precondition(why))
    }

    pub fn submit(&self, text: &str) -> Result<SubmitAck, HostError> {
        let kind = self.host.kind().as_str();
        let send = || Ok(self.host.submit_input(self.session(), text));
        let owned = || writer_lease::content(kind, &self.writer(), send);
        let refused = |why| SubmitAck {
            mutation: HostMutation::Refused(why),
            turn: None,
            started: None,
        };
        match self.admitted(owned) {
            Ok(Ok(sent)) => sent,
            Ok(Err(why)) => Ok(refused(HostRefusal::Precondition(why))),
            Err(why) => Ok(refused(why)),
        }
    }

    pub fn press(&self, keys: &[HostKey]) -> Result<HostMutation, HostError> {
        let send = || self.host.send_keys(self.session(), keys);
        self.admitted(send)
            .unwrap_or_else(|why| Ok(HostMutation::Refused(why)))
    }

    pub fn interrupt(&self) -> Result<InterruptOutcome, HostError> {
        let send = || self.host.interrupt(self.session(), INTERRUPT_WAIT);
        self.admitted(send)
            .unwrap_or_else(|why| Ok(InterruptOutcome::Refused(why)))
    }

    pub fn fence(&self) -> Result<TerminationFence, HerdrGateRefusal> {
        close_recorded(&self.at, &self.nonce)
    }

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

    pub fn end(&self) -> Result<(), NotEnded> {
        end_session(self.host(), self.session(), &|| self.liveness())
    }

    pub fn liveness(&self) -> HostLiveness {
        match live_process(self.host(), self.session()) {
            Ok(Some(process)) => (self.expected.root == process).into(),
            Ok(None) => HostLiveness::DeadOrAbsent,
            Err(_) => HostLiveness::ProbeError,
        }
    }

    #[cfg(unix)]
    fn reading(&self) -> PaneReading {
        match self.liveness() {
            HostLiveness::Live => PaneReading::Present {
                root: self.expected.root.clone(),
                provider: PaneProvider::Execution(self.expected.provider_process.clone()),
            },
            HostLiveness::DeadOrAbsent => PaneReading::Missing,
            HostLiveness::ProbeError => {
                PaneReading::Unreadable("the session core did not answer".into())
            }
        }
    }

    pub fn gone(&self) -> bool {
        self.liveness() == HostLiveness::DeadOrAbsent
    }
}

impl RecordedExecution for CoreExecution {
    #[cfg(unix)]
    fn retired_ended(&self) -> bool {
        self.gone()
    }

    fn working_dir(&self) -> Option<PathBuf> {
        let cwd = self.host().current_working_dir(self.session());
        cwd.ok().flatten().filter(|_| !self.gone())
    }

    fn presence(&self) -> Option<HostPresence> {
        Some(self.liveness().into())
    }

    fn kept_dir(&self) -> Option<Option<PathBuf>> {
        match self.gone() {
            true => Some(None),
            false => self.working_dir().map(Some),
        }
    }

    #[cfg(unix)]
    fn keeps_turn_target(&self) -> bool {
        true
    }

    fn capture(&self, history_lines: u32) -> Option<Captured> {
        let screen = self.host().capture_screen(self.session(), history_lines);
        (self.liveness() == HostLiveness::Live).then(|| (self.host().kind().as_str(), screen))
    }
}

pub enum Execution {
    Core(Box<CoreExecution>),
    Herdr(HerdrTarget),
}

impl Execution {
    pub fn fence(&self) -> Result<TerminationFence, HerdrGateRefusal> {
        match self {
            Self::Core(core) => core.fence(),
            Self::Herdr(target) => target.termination_fence(),
        }
    }

    #[cfg(unix)]
    pub fn check_child_close(&self) -> Result<(), String> {
        match self {
            Self::Core(_) => Ok(()),
            Self::Herdr(target) => target.check_child_close(),
        }
    }
}

pub fn execution_host(record: &HostedExecution) -> Option<Execution> {
    match CoreExecution::of(record) {
        Some(core) => Some(Execution::Core(Box::new(core))),
        None => recorded_target(record).map(Execution::Herdr),
    }
}

pub fn working_dir(record: &HostedExecution) -> Option<PathBuf> {
    recorded(record).working_dir()
}

pub fn kept_dir(record: &HostedExecution) -> Option<Option<PathBuf>> {
    recorded(record).kept_dir()
}

#[cfg(unix)]
pub fn keeps_turn_target(record: &HostedExecution) -> bool {
    recorded(record).keeps_turn_target()
}

pub fn capture_execution(
    record: &HostedExecution,
    history_lines: u32,
) -> Option<(&'static str, Result<String, HostError>)> {
    recorded(record).capture(history_lines)
}

pub fn local_hosts(herdr_on: bool) -> Vec<HostKind> {
    let herdr = (herdr_on && serves_herdr()).then_some(HostKind::Herdr);
    let cores = local_cores().into_iter().map(|core| core.host);
    cores.chain(herdr).collect()
}

pub async fn execution_alive(record: &HostedExecution) -> bool {
    let Some(execution) = execution_host(record) else {
        return false;
    };
    let read = tokio::task::spawn_blocking(move || match execution {
        Execution::Core(core) => core.liveness() == HostLiveness::Live,
        Execution::Herdr(target) => target.execution_alive(),
    });
    read.await.unwrap_or(false)
}

#[cfg(unix)]
pub fn end_reader(record: &HostedExecution) -> Option<Box<dyn Fn() -> Proof + Send>> {
    if let Some(core) = CoreExecution::of(record) {
        return Some(Box::new(move || {
            let reading = core.reading();
            let ended = matches!(reading, PaneReading::Missing);
            Proof { reading, ended }
        }));
    }
    let view = recorded_view(record)?;
    let record = record.clone();
    Some(Box::new(move || {
        let reading = view.read_execution();
        let ended = view.ended(&record, &reading);
        Proof { reading, ended }
    }))
}

#[cfg(unix)]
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

#[cfg(unix)]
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
        match self.core.reading() {
            PaneReading::Present { .. } => HerdrPaneReading::Present(self.running.clone()),
            PaneReading::Missing => HerdrPaneReading::Missing,
            PaneReading::Unreadable(why) => HerdrPaneReading::Unreadable(why),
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

#[cfg(any(test, feature = "test-support"))]
pub mod session_core_rig_tests;
#[cfg(all(test, unix))]
mod tests;
