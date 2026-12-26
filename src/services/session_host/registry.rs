use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
use std::time::{Duration, Instant};

use sqlx::PgPool;

use super::adopted::{self, AdoptedPane, AdoptedStanding};
#[cfg(unix)]
use super::herdr::contract::ForegroundProcesses;
#[cfg(unix)]
use super::herdr::pane_probe::{self, EvidenceGap, ProbeRequest};
use super::herdr::pane_probe::{HostOs, ProcessOs, process_ended, start_text};
#[cfg(unix)]
use super::herdr::transport::socket_witness;
#[cfg(unix)]
use super::herdr_gate::adopted_marker_absent;
use super::herdr_gate::{
    CORE_MUTATION_WAIT, HerdrTarget, Mutation, MutationPermit, PermitResult, admit_recorded,
    close_recorded, same_conversation,
};
#[cfg(unix)]
use super::herdr_registry::recorded_view;
use super::herdr_registry::{self, HerdrExecution, recorded_target, serves_herdr};
use super::model::{
    HostError, HostKey, HostKind, HostLiveness, HostMutation, HostPresence, HostRefusal,
    HostSessionRef, HostStatusObservation, InterruptOutcome, SubmitAck, TerminateOutcome,
};
#[cfg(unix)]
use super::traits::SessionProcesses;
use super::traits::{Captured, InteractiveSessionHost, RecordedExecution};
use super::turn_switch::herdr_turn_switched_on_for;
#[cfg(unix)]
use super::{
    HerdrEndpointId, HerdrExecutionReader, HerdrPaneEvidence, HerdrPaneReading, ServerWitness,
    SocketHerdrReader,
};
use super::{HerdrGateRefusal, PaneProvider, PaneReading, TerminationFence};
use crate::config::session_hosts::boot::{ChannelEndpoint, local_cores, local_node};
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
#[cfg(unix)]
const EVIDENCE_WAIT: Duration = Duration::from_secs(2);

type Opened = Result<Option<Box<dyn InteractiveSessionHost>>, String>;

struct Registered {
    kind: HostKind,
    default_socket: Option<fn() -> Option<PathBuf>>,
    open: fn(&Path) -> Opened,
    takes_turns: fn(&ProviderKind) -> bool,
    input_waits_for_still_screen: bool,
    #[cfg(unix)]
    list: Option<fn(&mut Command, Option<&Path>)>,
    onboarding: Option<(&'static str, EngineInstall)>,
    #[cfg(unix)]
    names_session: fn(&str) -> bool,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Copy, serde::Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum EngineInstall {
    Run(&'static str),
    Open(&'static str),
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct OnboardingEngine {
    pub engine: &'static str,
    pub note: &'static str,
    pub usability: CoreEngineUsability,
    pub install: EngineInstall,
}

macro_rules! install_script {
    ($url:literal, $args:literal) => {
        EngineInstall::Run(concat!(
            "script=$(curl -fsSL ",
            $url,
            r#") && printf '%s\n' "$script" | sh"#,
            $args
        ))
    };
}

const REX_INSTALL: EngineInstall = if cfg!(target_os = "macos") {
    EngineInstall::Open("https://www.superlogical.com/rex/download")
} else {
    install_script!(
        "https://pkgs.superlogical.com/rex/install.sh",
        " -s -- --user"
    )
};

const HOSTS: [Registered; 3] = [
    Registered {
        kind: HostKind::Herdr,
        default_socket: None,
        open: |_| Ok(None),
        takes_turns: herdr_turn_switched_on_for,
        input_waits_for_still_screen: false,
        #[cfg(unix)]
        list: None,
        onboarding: None,
        #[cfg(unix)]
        names_session: |address| !hc_address(address) && !rex_address(address),
    },
    Registered {
        kind: HostKind::HerdrCore,
        default_socket: Some(hc_socket),
        open: herdr_core,
        takes_turns: |_| true,
        input_waits_for_still_screen: true,
        #[cfg(unix)]
        list: Some(list_hc),
        onboarding: Some((
            "Herdr의 공개 터미널 엔진이에요. Linux와 macOS에서 명령 한 줄로 설치해요.",
            install_script!("https://releases.herdr.dev/core/install.sh", ""),
        )),
        #[cfg(unix)]
        names_session: hc_address,
    },
    Registered {
        kind: HostKind::Rex,
        default_socket: Some(rex_socket),
        open: rex,
        takes_turns: |_| true,
        input_waits_for_still_screen: false,
        #[cfg(unix)]
        list: Some(list_rex),
        onboarding: Some((
            "Superlogical의 터미널이에요. Linux는 서버만, macOS는 앱으로 설치해요.",
            REX_INSTALL,
        )),
        #[cfg(unix)]
        names_session: rex_address,
    },
];

fn registered(kind: HostKind) -> Option<&'static Registered> {
    HOSTS.iter().find(|host| host.kind == kind)
}

#[cfg(unix)]
fn hc_address(address: &str) -> bool {
    let id = address.strip_prefix('t').unwrap_or_default();
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

#[cfg(unix)]
fn rex_address(address: &str) -> bool {
    address.contains('|')
}

#[cfg(unix)]
pub(super) fn names_session(kind: HostKind, address: &str) -> bool {
    registered(kind).is_some_and(|host| (host.names_session)(address))
}

pub fn hosted_kinds() -> impl Iterator<Item = HostKind> {
    HOSTS.iter().map(|host| host.kind)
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
fn check_engine(host: &Registered, socket: Option<&Path>) -> Option<CoreEngineUsability> {
    let list = host.list?;
    let label = host.kind.label();
    let root = crate::config::runtime_root().unwrap_or_default();
    let binary = core_binary(label, &root.join(label));
    Some(probe_engine(
        binary,
        |command| list(command, socket),
        Duration::from_secs(5),
    ))
}

pub fn onboarding_engines(_cores: &[ChannelEndpoint]) -> Vec<OnboardingEngine> {
    #[cfg(unix)]
    return HOSTS
        .iter()
        .filter_map(|host| {
            let (note, install) = host.onboarding?;
            let core = _cores.iter().find(|core| core.host == host.kind);
            let usability = check_engine(host, core.map(|core| core.socket_path.as_path()))?;
            Some(OnboardingEngine {
                engine: host.kind.label(),
                note,
                usability,
                install,
            })
        })
        .collect();
    #[cfg(not(unix))]
    Vec::new()
}

#[cfg(unix)]
fn list_hc(command: &mut Command, socket: Option<&Path>) {
    command.arg("ls");
    if let Some(socket) = socket {
        command.env("HC_SOCKET", socket);
    }
}

#[cfg(unix)]
fn list_rex(command: &mut Command, socket: Option<&Path>) {
    if let Some(socket) = socket {
        command.args(["-S", &format!("unix://{}", socket.display())]);
    }
    command.args(["--autostart=false", "ls"]);
}

#[cfg(unix)]
fn probe_engine(
    binary: Option<PathBuf>,
    list: impl FnOnce(&mut Command),
    timeout: Duration,
) -> CoreEngineUsability {
    use CoreEngineUsability::*;

    let Some(binary) = binary else { return Absent };
    let Some(home) = crate::utils::home_path::env_first_home_dir() else {
        return Unanswered("HOME unavailable".into());
    };
    let mut command = Command::new(binary);
    command
        .env_clear()
        .envs(super::autostart::spawn::server_env(&home));
    let paths = "XDG_RUNTIME_DIR XDG_CONFIG_HOME XDG_DATA_HOME XDG_STATE_HOME HC_SOCKET REX_RUNTIME_DIR REX_SERVER";
    for key in paths.split_whitespace() {
        if let Some(value) = std::env::var_os(key)
            && (Path::new(&value).is_absolute() || value.to_string_lossy().starts_with("unix:///"))
        {
            command.env(key, value);
        }
    }
    command.envs(std::env::var_os("HC_SESSION").map(|value| ("HC_SESSION", value)));
    list(&mut command);
    match run_bounded(command, timeout, "list command timed out") {
        Ok(()) => Usable,
        Err(detail) => Unanswered(detail),
    }
}

#[cfg(unix)]
fn run_bounded(mut command: Command, timeout: Duration, timed_out: &str) -> Result<(), String> {
    use crate::services::process::{
        GroupStop, capture_group_output, configure_child_process_group,
    };
    use crate::utils::redact::redact_known_secrets;
    use std::process::Stdio;

    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::services::platform::binary_resolver::apply_runtime_path(&mut command);
    configure_child_process_group(&mut command);
    let output = command
        .spawn()
        .and_then(|child| capture_group_output(child, timeout, 16 * 1024, || false))
        .map_err(|error| redact_known_secrets(&error.to_string()))?;
    if output.stop == GroupStop::Exited && output.status.success() {
        return Ok(());
    }
    let stream = if output.stderr.bytes.is_empty() && output.stop == GroupStop::Exited {
        &output.stdout
    } else {
        &output.stderr
    };
    let mut detail = if stream.bytes.is_empty() {
        if output.stop == GroupStop::TimedOut {
            timed_out.into()
        } else {
            output.status.to_string()
        }
    } else {
        redact_known_secrets(&String::from_utf8_lossy(&stream.bytes))
    };
    if stream.dropped() != 0 || output.capture_incomplete {
        detail.push_str("\n[output truncated]");
    }
    Err(detail)
}

pub fn install_engine(label: &str) -> Result<(), String> {
    let host = HostKind::from_label(label).and_then(registered);
    match host.and_then(|host| host.onboarding) {
        Some((_, install)) => install_selected(install),
        _ => Err(format!("{label:?} has no install command here")),
    }
}

pub fn install_selected(install: EngineInstall) -> Result<(), String> {
    match install {
        EngineInstall::Run(script) => run_install(script, Duration::from_secs(600)),
        EngineInstall::Open(_) => Err("installation requires manual action".into()),
    }
}

#[cfg(unix)]
fn run_install(script: &str, timeout: Duration) -> Result<(), String> {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script]);
    run_bounded(command, timeout, "install command timed out")
}

#[cfg(not(unix))]
fn run_install(_: &str, _: Duration) -> Result<(), String> {
    Err("engine install is not supported on this platform".into())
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

fn core_binary(name: &str, _socket: &Path) -> Option<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    let fake = fake_binary(_socket)?;
    #[cfg(any(test, feature = "test-support"))]
    let name = fake.to_str()?;
    crate::services::platform::binary_resolver::resolve_binary_with_login_shell(name)
        .map(PathBuf::from)
}

pub fn onboarding_core(_kind: HostKind, _cores: &[ChannelEndpoint]) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        let host = registered(_kind)?;
        let socket = _cores
            .iter()
            .find(|core| core.host == _kind)
            .map(|core| core.socket_path.clone())
            .or_else(host.default_socket?)?;
        if socket.is_absolute() && check_engine(host, Some(&socket))? == CoreEngineUsability::Usable
        {
            return Some(socket);
        }
    }
    None
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key).map(PathBuf::from)
}

fn xdg_home(key: &str, fallback: &str) -> Option<PathBuf> {
    env_path(key).or_else(|| dirs::home_dir().map(|home| home.join(fallback)))
}

fn xdg_runtime() -> Option<PathBuf> {
    let runtime = env_path("XDG_RUNTIME_DIR");
    #[cfg(unix)]
    let runtime = runtime.or_else(|| {
        let path = PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() }));
        path.is_dir().then_some(path)
    });
    runtime
}

fn hc_socket() -> Option<PathBuf> {
    if let Some(socket) = env_path("HC_SOCKET") {
        return Some(socket);
    }
    let config = xdg_home("XDG_CONFIG_HOME", ".config")?.join("herdr-core/config.toml");
    if config.try_exists().ok()? {
        let text = std::fs::read_to_string(config).ok()?;
        let doc = text.parse::<toml_edit::DocumentMut>().ok()?;
        if let Some(socket) = doc.get("socket") {
            return socket.as_str().map(PathBuf::from);
        }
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

fn rex_socket() -> Option<PathBuf> {
    if let Some(server) = env_path("REX_SERVER") {
        if server.is_absolute() {
            return Some(server);
        }
        let path = server.to_str()?.strip_prefix("unix://")?;
        let url = url::Url::parse(&format!("file://{path}")).ok()?;
        return url.to_file_path().ok();
    }
    let fallback = || {
        if cfg!(target_os = "macos") {
            dirs::data_dir().map(|dir| dir.join("rex"))
        } else {
            xdg_home("XDG_STATE_HOME", ".local/state").map(|dir| dir.join("rex/run"))
        }
    };
    let dir = env_path("REX_RUNTIME_DIR")
        .or_else(|| xdg_runtime().map(|dir| dir.join("rex")))
        .or_else(fallback)?;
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

#[cfg(unix)]
pub(super) fn external_execution(
    host: &dyn InteractiveSessionHost,
    handle: &str,
    witness: &ServerWitness,
    (provider, nonce): (&str, &str),
) -> Result<ExpectedExecution, EvidenceGap> {
    let session = HostSessionRef {
        kind: host.kind(),
        name: handle,
    };
    let read = || {
        let now = host.processes(session).map(|now| match now {
            Some(SessionProcesses {
                root,
                foreground: Some(pid),
            }) => (Some(root), ForegroundProcesses::Listed(vec![pid])),
            now => (now.map(|now| now.root), ForegroundProcesses::Unreported),
        });
        (shown(now), socket_witness(&witness.socket))
    };
    let request = ProbeRequest {
        provider,
        nonce,
        external: true,
        root_may_run_it: true,
        launched_at: std::time::UNIX_EPOCH,
        witness,
        window: EVIDENCE_WAIT,
    };
    pane_probe::probe(&read, &HostOs, &request)
}

#[cfg(unix)]
fn shown<T>(read: Result<T, impl std::fmt::Debug>) -> Result<T, String> {
    read.map_err(|why| format!("{why:?}"))
}

pub struct CoreExecution {
    host: Box<dyn InteractiveSessionHost>,
    at: HostedLocation,
    nonce: String,
    expected: ExpectedExecution,
    adopted: Option<HostedExecution>,
    pub(super) cancel_pin: parking_lot::Mutex<Option<MutationPermit>>,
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
    key: &str,
    idle: bool,
    liveness: &dyn Fn() -> HostLiveness,
) -> Result<(), NotEnded> {
    let left = || match liveness() {
        HostLiveness::DeadOrAbsent => host
            .left_idle(session, key)
            .map_or(HostLiveness::ProbeError, HostLiveness::from),
        seen => seen,
    };
    let seen = if idle { liveness() } else { left() };
    match seen {
        HostLiveness::DeadOrAbsent if idle => {
            return Err(NotEnded::Refused("idle execution changed".into()));
        }
        HostLiveness::DeadOrAbsent => return Ok(()),
        HostLiveness::ProbeError => {
            return Err(NotEnded::Refused("session host did not answer".into()));
        }
        HostLiveness::Live => {}
    }
    let sent = if idle {
        host.terminate_idle(session, key)
    } else {
        host.terminate(session)
    };
    match sent {
        Ok(TerminateOutcome::Refused(why)) => {
            return Err(NotEnded::Refused(format!("{why:?}")));
        }
        Err(error) => return Err(NotEnded::Refused(format!("{error:?}"))),
        Ok(_) => {}
    }
    let deadline = Instant::now() + EXIT_WAIT;
    loop {
        match left() {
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
            adopted: record.external().is_some().then(|| record.clone()),
            cancel_pin: Default::default(),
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

    pub(super) fn permit(&self, mutation: Mutation) -> PermitResult {
        admit_recorded(&self.at, &self.nonce, mutation)
    }

    fn admitted<R>(
        &self,
        permit: PermitResult,
        send: impl FnOnce() -> R,
    ) -> Result<R, HostRefusal> {
        let live = || match &self.adopted {
            Some(record) => adopted::write_while_bound(record, || {
                (self.standing() == Ok(AdoptedStanding::Live)).then(send)
            })
            .flatten(),
            None => (self.liveness() == HostLiveness::Live).then(send),
        };
        let why = match permit.map(|_permit| live()) {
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
        match self.admitted(self.permit(Mutation::Input), owned) {
            Ok(Ok(sent)) => sent,
            Ok(Err(why)) => Ok(refused(HostRefusal::Precondition(why))),
            Err(why) => Ok(refused(why)),
        }
    }

    pub fn press(&self, keys: &[HostKey]) -> Result<HostMutation, HostError> {
        let send = || self.host.send_keys(self.session(), keys);
        self.admitted(self.permit(Mutation::Input), send)
            .unwrap_or_else(|why| Ok(HostMutation::Refused(why)))
    }

    pub fn press_in(
        &self,
        window: super::model::Osc7501Record,
        key: HostKey,
        current: impl FnOnce() -> bool,
    ) -> Option<Result<HostMutation, HostError>> {
        use super::model::HostStatusObservation::{Exited, Reported};
        let refused = |why| Some(Ok(HostMutation::Refused(why)));
        let send = || {
            if !current() {
                return None;
            }
            match self.host.observe_status(self.session()) {
                Reported(seen) if seen == window => {
                    Some(self.host.send_keys(self.session(), &[key]))
                }
                Reported(_) | Exited => None,
                other => refused(HostRefusal::NotReady(format!("{other:?}"))),
            }
        };
        self.admitted(self.permit(Mutation::Input), send)
            .unwrap_or_else(refused)
    }

    pub fn interrupt(&self) -> Result<InterruptOutcome, HostError> {
        let send = || match self.adopted {
            None => self.host.interrupt(self.session(), INTERRUPT_WAIT),
            Some(_) => {
                self.host
                    .send_keys(self.session(), &[HostKey::Escape])
                    .map(|sent| match sent {
                        HostMutation::Confirmed => InterruptOutcome::SentUnverified,
                        HostMutation::Refused(why) => InterruptOutcome::Refused(why),
                        HostMutation::Indeterminate(why) => InterruptOutcome::Indeterminate(why),
                    })
            }
        };
        let pin = self.cancel_pin.lock().take();
        let permit = pin.map_or_else(|| self.permit(Mutation::Cancel(CORE_MUTATION_WAIT)), Ok);
        self.admitted(permit, send)
            .unwrap_or_else(|why| Ok(InterruptOutcome::Refused(why)))
    }

    fn closable(&self) -> Result<(), HerdrGateRefusal> {
        match self.adopted {
            Some(_) => Err(HerdrGateRefusal::ExternalOwned),
            None => Ok(()),
        }
    }

    pub fn fence(&self) -> Result<TerminationFence, HerdrGateRefusal> {
        self.closable()?;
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

    pub(super) fn rests(&self) -> bool {
        match self.host().observe_status(self.session()) {
            HostStatusObservation::Reported(now) => now.rests(),
            seen => seen == HostStatusObservation::Silent,
        }
    }

    pub fn end(&self) -> Result<(), NotEnded> {
        self.end_scoped(false)
    }

    pub fn end_scoped(&self, idle: bool) -> Result<(), NotEnded> {
        self.closable()
            .map_err(|why| NotEnded::Refused(format!("{why:?}")))?;
        if idle && !self.rests() {
            return Err(NotEnded::Refused("host did not confirm idle".into()));
        }
        end_session(self.host(), self.session(), &self.nonce, idle, &|| {
            self.liveness()
        })
    }

    #[cfg(unix)]
    pub fn end_left(&self) -> Result<(), NotEnded> {
        end_session(
            self.host(),
            self.session(),
            &self.nonce,
            false,
            &|| match self.liveness() {
                HostLiveness::Live => HostLiveness::ProbeError,
                seen => seen,
            },
        )
    }

    pub fn liveness(&self) -> HostLiveness {
        if self.adopted.is_some() {
            return match self.standing() {
                Ok(AdoptedStanding::Ended) => HostLiveness::DeadOrAbsent,
                Ok(AdoptedStanding::Live | AdoptedStanding::Moved) => HostLiveness::Live,
                Err(_) => HostLiveness::ProbeError,
            };
        }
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

    #[cfg(unix)]
    fn still_runs(&self, record: &HostedExecution) -> Result<(), String> {
        shown(adopted_marker_absent(&record.owner.logical_key))?;
        shown(self.host.answers())?;
        let witness = shown(socket_witness(Path::new(&self.at.socket_addr)))?;
        let run = (record.owner.provider.as_str(), self.nonce.as_str());
        let read = external_execution(self.host(), &self.at.pane_id, &witness, run);
        let (now, then) = (shown(read)?, &self.expected);
        let same = now.root == then.root && now.provider_process == then.provider_process;
        same.then_some(())
            .ok_or_else(|| "the terminal runs another process".into())
    }

    #[cfg(not(unix))]
    fn still_runs(&self, _: &HostedExecution) -> Result<(), String> {
        Err("no session core runs on this platform".into())
    }
}

impl AdoptedPane for CoreExecution {
    fn standing(&self) -> Result<AdoptedStanding, String> {
        let record = self.adopted.as_ref().ok_or("not an adopted session")?;
        let talks = self
            .still_runs(record)
            .map(|()| same_conversation(record, &HostOs));
        match talks {
            Ok(Some(true)) => Ok(AdoptedStanding::Live),
            Ok(Some(false)) => Ok(AdoptedStanding::Moved),
            _ if process_ended(&HostOs, &self.expected.provider_process) == Ok(true) => {
                Ok(AdoptedStanding::Ended)
            }
            Ok(None) => Err("the conversation it runs is not proven".into()),
            Err(why) => Err(why),
        }
    }
}

pub fn adopted_pane(record: &HostedExecution) -> Option<std::sync::Arc<dyn AdoptedPane>> {
    match CoreExecution::of(record) {
        Some(core) => Some(std::sync::Arc::new(core)),
        None => herdr_registry::adopted_pane(record),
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
            Self::Core(core) => shown(core.closable()),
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
pub async fn retire_proven(
    pool: &PgPool,
    row: &HostedObservation,
    record: &HostedExecution,
    proof: &Proof,
) -> Result<Retired, RetireRefusal> {
    let created = CoreExecution::of(record).filter(|core| core.adopted.is_none());
    if let Some(core) = created.filter(|_| proof.ended) {
        let ended = tokio::task::spawn_blocking(move || core.end_left()).await;
        let ended = ended.unwrap_or(Err(NotEnded::Unanswered));
        ended.map_err(|why| RetireRefusal::Changed(format!("{why:?}")))?;
    }
    retire::on_reading(pool, row, record, &proof.reading, proof.ended).await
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
    let proof = prove(row).await?;
    if scope == Scope::Missing && !matches!(proof.reading, PaneReading::Missing) {
        return Err(RetireRefusal::Unproven("pane is not confirmed missing"));
    }
    let retired = retire_proven(pool, row, record, &proof).await?;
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
        let peer = socket_witness(Path::new(&self.endpoint.socket_addr)).ok();
        (self.read_pane(handle), peer)
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod session_core_rig_tests;
#[cfg(all(test, unix))]
mod tests;
