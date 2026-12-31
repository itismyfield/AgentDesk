use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
use std::time::{Duration, Instant};

use sqlx::PgPool;

use super::host_action_gate::{
    CORE_MUTATION_WAIT, Mutation, MutationPermit, PermitResult, admit_recorded, close_recorded,
};
use super::hosted::observe::process_stamp;
use super::hosted::pane_probe::{HostOs, ProcessOs, RecordedProcess, recorded_process};
use super::model::{
    HostError, HostKey, HostKind, HostLiveness, HostMutation, HostPresence, HostRefusal,
    HostSessionRef, HostStatusObservation, InterruptOutcome, SubmitAck, TerminateOutcome,
};
pub use super::traits::CoreEngineUsability;
use super::traits::{InteractiveSessionHost, SessionProcesses};
#[cfg(unix)]
use super::{
    HostedEndpointId, HostedExecutionReader, HostedPaneEvidence, HostedPaneReading, ServerWitness,
    traits::ServerProbe,
};
use super::{HostedGateRefusal, PaneProvider, PaneReading, TerminationFence};
use crate::config::session_hosts::boot::{ChannelEndpoint, local_node};
use crate::db::dispatched_sessions::hosted_execution::{
    ExpectedExecution, HostedExecution, HostedLocation, HostedObservation, HostedRecord,
    ProcessStamp,
};
pub use crate::domain::host_observation::hosted_kinds;
use crate::domain::provider::ProviderKind;
use crate::services::hosted_launch::retire::{self, Proof, RetireRefusal, Retired, Scope};
use crate::services::tui_input::writer_lease;

#[cfg(unix)]
const LIST_WAIT: Duration = Duration::from_secs(5);
const EXIT_WAIT: Duration = Duration::from_secs(5);
const EXIT_POLL: Duration = Duration::from_millis(50);
const INTERRUPT_WAIT: Duration = Duration::from_secs(5);

type Opened = Result<Option<Box<dyn InteractiveSessionHost>>, String>;

pub(super) struct Registered {
    pub(super) kind: HostKind,
    pub(super) default_socket: fn() -> Option<PathBuf>,
    #[cfg(unix)]
    pub(super) open: fn(&Path) -> Opened,
    pub(super) codex_args: &'static [&'static str],
    #[cfg(unix)]
    pub(super) list_args: &'static [&'static str],
    #[cfg(unix)]
    pub(super) list_env: Option<&'static str>,
    pub(super) attach: Option<fn(&str) -> Option<String>>,
    pub(super) pane_ids: fn(&str) -> Vec<&str>,
    #[cfg(unix)]
    pub(super) target: for<'a> fn(&'a mut Command, &Path) -> &'a mut Command,
    #[cfg(unix)]
    pub(super) note: &'static str,
    pub(super) install: EngineInstall,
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
    #[serde(skip)]
    pub list: String,
    pub engine: &'static str,
    pub note: &'static str,
    pub usability: CoreEngineUsability,
    pub install: EngineInstall,
}

macro_rules! install_script {
    ($url:literal, $args:literal $(, $setup:literal)?) => {
        EngineInstall::Run(concat!(
            "script=$(curl -fsSL ",
            $url,
            r#") && printf '%s\n' "#,
            $($setup,)?
            r#""$script" | sh"#,
            $args
        ))
    };
}

pub(super) use install_script;

macro_rules! registered_hosts {
    ($(($kind:ident, $storage:ident, $module:ident, $($rest:tt)*)),+ $(,)?) => {
        const HOSTS: &[Registered] = &[$(super::$module::ENGINE),+];
    };
}

adk_base::session_host_engines!(registered_hosts);

pub(super) fn registered(kind: HostKind) -> Option<&'static Registered> {
    HOSTS.iter().find(|host| host.kind == kind)
}

#[cfg(unix)]
impl InteractiveSessionHost for ServerProbe<'_> {
    fn kind(&self) -> HostKind {
        self.0
    }

    fn liveness(&self, _: HostSessionRef<'_>) -> HostLiveness {
        HostLiveness::ProbeError
    }

    fn socket(&self) -> Option<&Path> {
        self.1
    }

    fn list_response(&self, timeout: Duration) -> CoreEngineUsability {
        use crate::domain::host_observation::endpoint_vars;
        use CoreEngineUsability::*;
        let label = self.0.label();
        let root = crate::config::runtime_root().unwrap_or_default();
        let binary = core_binary(label, &root.join(label));
        let Some((host, binary)) = registered(self.0).zip(binary) else {
            return Absent;
        };
        let Some(home) = crate::utils::home_path::env_first_home_dir() else {
            return Unanswered("HOME unavailable".into());
        };
        let mut command = Command::new(binary);
        command
            .env_clear()
            .envs(super::hosted::server_env::server_env(&home));
        let paths = "XDG_RUNTIME_DIR XDG_CONFIG_HOME XDG_DATA_HOME XDG_STATE_HOME";
        for key in paths.split_ascii_whitespace().chain(endpoint_vars()) {
            if let Some(value) = std::env::var_os(key)
                && (Path::new(&value).is_absolute()
                    || value.to_string_lossy().starts_with("unix:///"))
            {
                command.env(key, value);
            }
        }
        if let Some(key) = host.list_env {
            command.envs(std::env::var_os(key).map(|value| (key, value)));
        }
        if let Some(path) = self.1 {
            (host.target)(&mut command, path);
        }
        command.args(host.list_args);
        run_bounded(command, timeout, "list command timed out").map_or_else(Unanswered, |_| Usable)
    }
}

pub fn onboarding_engines(_cores: &[ChannelEndpoint]) -> Vec<OnboardingEngine> {
    #[cfg(unix)]
    return HOSTS
        .iter()
        .map(|host| {
            let core = _cores.iter().find(|core| core.host == host.kind);
            OnboardingEngine {
                engine: host.kind.label(),
                list: format!("{} {}", host.kind.label(), host.list_args.join(" ")),
                note: host.note,
                usability: ServerProbe(host.kind, core.map(|c| c.socket_path.as_path()))
                    .list_response(LIST_WAIT),
                install: host.install,
            }
        })
        .collect();
    #[cfg(not(unix))]
    Vec::new()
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
    match HOSTS.iter().find(|host| host.kind.label() == label) {
        Some(host) => install_selected(host.install),
        None => Err("No install command for this selection".into()),
    }
}

pub fn install_selected(install: EngineInstall) -> Result<(), String> {
    match install {
        EngineInstall::Run(script) => run_install(script, Duration::from_secs(600))
            .map_err(|error| format!("{error}\nRun manually:\n{script}")),
        EngineInstall::Open(url) => Err(format!("installation requires manual action: {url}")),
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

pub fn pane_ids(at: &HostedLocation) -> Option<Vec<&str>> {
    let host = registered(HostKind::from_persisted(&at.host)?)?;
    Some((host.pane_ids)(&at.pane_id))
}

pub fn attach_command(at: &HostedLocation) -> Option<String> {
    let host = registered(HostKind::from_persisted(&at.host)?)?;
    let attach = host.attach?;
    let socket = (host.default_socket)()?;
    (socket.is_absolute() && socket.as_path() == Path::new(&at.socket_addr)).then_some(())?;
    attach(&at.pane_id)
}

pub fn reports_choice_windows(kind: HostKind) -> bool {
    registered(kind).is_some()
}

pub fn takes_turns(kind: HostKind, _: &ProviderKind) -> bool {
    registered(kind).is_some()
}

#[cfg(unix)]
pub fn core_host(kind: HostKind, socket: &Path) -> Opened {
    registered(kind).map_or(Ok(None), |host| (host.open)(socket))
}

#[cfg(not(unix))]
pub fn core_host(_: HostKind, _: &Path) -> Opened {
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

pub(super) fn core_binary(name: &str, _socket: &Path) -> Option<PathBuf> {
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
            .or_else(host.default_socket)?;
        let probe = ServerProbe(_kind, Some(&socket));
        if socket.is_absolute() && probe.list_response(LIST_WAIT) == CoreEngineUsability::Usable {
            return Some(socket);
        }
    }
    None
}

pub(super) fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key).map(PathBuf::from)
}

pub(super) fn xdg_home(key: &str, fallback: &str) -> Option<PathBuf> {
    env_path(key).or_else(|| dirs::home_dir().map(|home| home.join(fallback)))
}

pub(super) fn xdg_runtime() -> Option<PathBuf> {
    let runtime = env_path("XDG_RUNTIME_DIR");
    #[cfg(unix)]
    let runtime = runtime.or_else(|| {
        let path = PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() }));
        path.is_dir().then_some(path)
    });
    runtime
}

pub fn live_process(
    host: &dyn InteractiveSessionHost,
    session: HostSessionRef<'_>,
) -> Result<Option<ProcessStamp>, HostError> {
    Ok(stamped(host, session, None)?.map(|(stamp, _)| stamp))
}

fn stamped(
    host: &dyn InteractiveSessionHost,
    session: HostSessionRef<'_>,
    tick: Option<Instant>,
) -> Result<Option<(ProcessStamp, SessionProcesses)>, HostError> {
    let Some(now) = host.snapshot(session, tick)? else {
        return Ok(None);
    };
    match process_stamp(now.root) {
        Ok(stamp) => Ok(Some((stamp, now))),
        Err(_)
            if HostOs.exists(now.root) == Ok(false)
                || host.liveness(session) == HostLiveness::DeadOrAbsent =>
        {
            Ok(None)
        }
        Err(_) => Err(HostError::Protocol(
            "the session's process is unreadable".into(),
        )),
    }
}

pub struct CoreExecution {
    host: Box<dyn InteractiveSessionHost>,
    at: HostedLocation,
    nonce: String,
    expected: ExpectedExecution,
    external: bool,
    pub(super) cancel_pin: parking_lot::Mutex<Option<MutationPermit>>,
}

pub async fn execution_ended(
    record: &HostedExecution,
) -> Result<Option<bool>, tokio::task::JoinError> {
    let node = local_node();
    let record = record.clone();
    tokio::task::spawn_blocking(move || match recorded_on(&record, node.as_deref()).0 {
        HostLiveness::DeadOrAbsent => Some(true),
        HostLiveness::Live => Some(false),
        HostLiveness::ProbeError => None,
    })
    .await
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
        Self::on_node(record, &local_node()?)
    }

    fn on_node(record: &HostedExecution, node: &str) -> Option<Self> {
        let (at, expected) = record.location.as_ref().zip(record.expected.as_ref())?;
        (at.execution_node == node).then_some(())?;
        let kind = HostKind::from_persisted(&at.host)?;
        let host = core_host(kind, Path::new(&at.socket_addr)).ok()??;
        Some(Self {
            host,
            at: at.clone(),
            nonce: record.execution_nonce.clone(),
            expected: expected.clone(),
            external: record.external().is_some(),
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
        let live = || (self.liveness() == HostLiveness::Live).then(send);
        let why = match permit.map(|_permit| live()) {
            Ok(Some(sent)) => return Ok(sent),
            Ok(None) => "the recorded process is not confirmed".into(),
            Err(why) => format!("{why:?}"),
        };
        Err(HostRefusal::Precondition(why))
    }

    pub fn submit(&self, text: &str) -> Result<SubmitAck, HostError> {
        self.submit_checked(text, false)
    }

    pub(super) fn choice_pending(&self, claude_followup: bool) -> bool {
        matches!(self.host.observe_status(self.session()), HostStatusObservation::Reported(r)
            if r.kind == Some(super::model::BlockedKind::Permission)
                && !(claude_followup && self.expected.binding_provider == "claude"
                    && r.reported_at.is_some() && r.unlabelled()))
            || crate::services::agent_protocol::choice::permission_open(&self.nonce)
    }

    pub(super) fn submit_checked(
        &self,
        text: &str,
        claude_followup: bool,
    ) -> Result<SubmitAck, HostError> {
        let kind = self.host.kind().as_str();
        let mut waiting = false;
        let send = || {
            waiting = self.choice_pending(claude_followup);
            if waiting {
                return Err("waiting for a choice".into());
            }
            Ok(self.host.submit_input(self.session(), text))
        };
        let owned = || writer_lease::content(kind, &self.writer(), send);
        let refused = |why| SubmitAck {
            mutation: HostMutation::Refused(why),
            turn: None,
            started: None,
        };
        match self.admitted(self.permit(Mutation::Input), owned) {
            Ok(Ok(sent)) => sent,
            Ok(Err(_)) if waiting => Ok(refused(HostRefusal::WaitingForChoice)),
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
        keys: &[HostKey],
        text: Option<&str>,
        current: impl FnOnce() -> bool,
    ) -> Option<Result<HostMutation, HostError>> {
        use super::model::HostStatusObservation::{Exited, Reported};
        let refused = |why| Some(Ok(HostMutation::Refused(why)));
        let send = || {
            if !current() {
                return None;
            }
            match self.host.observe_status(self.session()) {
                Reported(seen)
                    if seen == window
                        && seen.window_stamp() == window.window_stamp()
                        && (seen.kind != Some(super::model::BlockedKind::Permission)
                            || seen.reported_at.is_some()) =>
                {
                    Some(match text {
                        Some(label) => self
                            .host
                            .submit_input(self.session(), label)
                            .map(|ack| ack.mutation),
                        None => self.host.send_keys(self.session(), keys),
                    })
                }
                Reported(_) | Exited => None,
                other => refused(HostRefusal::NotReady(format!("{other:?}"))),
            }
        };
        let owned = || match text {
            None => send(),
            Some(label) if label.trim_start().starts_with(['/', '!']) => None,
            Some(_) => {
                writer_lease::content(self.host.kind().as_str(), &self.writer(), || Ok(send()))
                    .unwrap_or_else(|why| refused(HostRefusal::Precondition(why)))
            }
        };
        self.admitted(self.permit(Mutation::Input), owned)
            .unwrap_or_else(refused)
    }

    pub fn interrupt(&self) -> Result<InterruptOutcome, HostError> {
        self.interrupt_then(|_| {})
    }

    pub(super) fn interrupt_then(
        &self,
        after: impl FnOnce(&InterruptOutcome),
    ) -> Result<InterruptOutcome, HostError> {
        let send = || self.host.interrupt(self.session(), INTERRUPT_WAIT);
        let pin = self.cancel_pin.lock().take();
        let permit = pin.map_or_else(|| self.permit(Mutation::Cancel(CORE_MUTATION_WAIT)), Ok);
        self.admitted(permit, || send().inspect(after))
            .unwrap_or_else(|why| Ok(InterruptOutcome::Refused(why)))
    }

    #[cfg(unix)]
    pub(super) fn commands(&self, before: &[u32]) -> Option<Vec<u32>> {
        let process = &self.expected.provider_process;
        let commands =
            crate::services::process::tree::command_roots(process.pid, Some(before)).ok()?;
        (process_liveness(process) == HostLiveness::Live).then_some(commands)
    }

    fn closable(&self) -> Result<(), HostedGateRefusal> {
        match self.external {
            true => Err(HostedGateRefusal::ExternalOwned),
            false => Ok(()),
        }
    }

    #[cfg(unix)]
    pub fn check_child_close(&self) -> Result<(), String> {
        self.closable().map_err(|why| format!("{why:?}"))
    }

    pub fn fence(&self) -> Result<TerminationFence, HostedGateRefusal> {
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

    fn snapshot(&self, tick: Option<Instant>) -> Result<Option<SessionProcesses>, HostError> {
        Ok(stamped(self.host(), self.session(), tick)?
            .and_then(|(stamp, now)| (stamp == self.expected.root).then_some(now)))
    }

    pub fn observed_status(&self, tick: Instant) -> HostStatusObservation {
        match self.snapshot(Some(tick)) {
            Ok(Some(now)) => now.status.map_or(
                HostStatusObservation::Silent,
                HostStatusObservation::Reported,
            ),
            Ok(None) => HostStatusObservation::Exited,
            Err(error) => HostStatusObservation::Unavailable(error),
        }
    }

    #[cfg(unix)]
    pub fn has_command_session(&self) -> std::io::Result<bool> {
        let process = &self.expected.provider_process;
        let current = || {
            self.expected.binding_nonce == self.nonce
                && process_liveness(process) == HostLiveness::Live
                && self.liveness() == HostLiveness::Live
        };
        Ok(current()
            && crate::services::process::tree::has_command_session(process.pid)?
            && current())
    }

    pub fn liveness(&self) -> HostLiveness {
        match self.snapshot(None) {
            Ok(now) => now.is_some().into(),
            Err(_) => HostLiveness::ProbeError,
        }
    }

    pub fn gone(&self) -> bool {
        self.liveness() == HostLiveness::DeadOrAbsent
    }

    pub fn working_dir(&self) -> Option<PathBuf> {
        self.kept_dir().flatten()
    }

    pub fn presence(&self) -> Option<HostPresence> {
        Some(self.liveness().into())
    }

    fn kept_dir(&self) -> Option<Option<PathBuf>> {
        match self.snapshot(None).ok()? {
            Some(now) => now.cwd.map(Some),
            None => Some(None),
        }
    }
}

pub fn execution_host(record: &HostedExecution) -> Option<Box<CoreExecution>> {
    CoreExecution::of(record).map(Box::new)
}

fn reading(expected: &ExpectedExecution, liveness: HostLiveness) -> PaneReading {
    match liveness {
        HostLiveness::Live => PaneReading::Present {
            root: expected.root.clone(),
            provider: PaneProvider::Execution(expected.provider_process.clone()),
        },
        HostLiveness::DeadOrAbsent => PaneReading::Missing,
        HostLiveness::ProbeError => {
            PaneReading::Unreadable("the session core did not answer".into())
        }
    }
}

pub(crate) fn process_liveness(process: &ProcessStamp) -> HostLiveness {
    match recorded_process(&HostOs, process) {
        RecordedProcess::ExactAlive => HostLiveness::Live,
        RecordedProcess::ProvenAbsent | RecordedProcess::Replaced => HostLiveness::DeadOrAbsent,
        RecordedProcess::Unreadable => HostLiveness::ProbeError,
    }
}

pub fn recorded_liveness_reader(
    record: &HostedExecution,
) -> Option<Box<dyn Fn() -> HostLiveness + Send>> {
    if !record.direct && !record.on_retired_host() && !record.retired_without_evidence() {
        record.expected.as_ref()?;
    }
    let node = local_node();
    let record = record.clone();
    Some(Box::new(move || recorded_on(&record, node.as_deref()).0))
}

pub fn recorded_liveness(record: &HostedExecution) -> HostLiveness {
    recorded_on(record, local_node().as_deref()).0
}

fn relay_process(record: &HostedExecution) -> std::io::Result<Option<ProcessStamp>> {
    if let Some(expected) = &record.expected {
        return Ok(Some(expected.root.clone()));
    }
    match crate::services::hosted_launch::read_relay_spec(record) {
        Ok(Some(spec)) => spec.process(),
        Ok(None) => Err(std::io::Error::other("relay identity changed")),
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && record.retired_without_evidence() =>
        {
            crate::services::agy_acp::relay::launch::Spec::retired_process(
                &record.owner.runtime_root,
                &record.execution_nonce,
            )
        }
        Err(error) => Err(error),
    }
}

fn recorded_root_on(
    record: &HostedExecution,
    node: Option<&str>,
) -> (HostLiveness, Option<ProcessStamp>) {
    use crate::db::dispatched_sessions::hosted_execution::HostedState;
    use crate::services::hosted_launch::{relay_inactive, unplaced};
    use HostLiveness::{DeadOrAbsent, ProbeError};
    if record.on_retired_host() {
        return (DeadOrAbsent, None);
    }
    let owner = &record.owner;
    if node != Some(owner.owner_node.as_str())
        || (record.direct
            && record.state == HostedState::Pending
            && unplaced::launch_in_flight(&record.execution_nonce))
    {
        return (ProbeError, None);
    }
    if record.direct {
        match relay_process(record) {
            Ok(Some(process)) => (process_liveness(&process), Some(process)),
            Ok(None)
                if record.retired_without_evidence()
                    || matches!(relay_inactive(record), Ok(true)) =>
            {
                (DeadOrAbsent, None)
            }
            _ => (ProbeError, None),
        }
    } else if record.retired_without_evidence() {
        (DeadOrAbsent, None)
    } else {
        let live = CoreExecution::on_node(record, &owner.owner_node)
            .map_or(ProbeError, |core| core.liveness());
        (live, None)
    }
}

pub fn recorded_root_liveness(record: &HostedExecution) -> HostLiveness {
    recorded_root_on(record, local_node().as_deref()).0
}

pub fn relay_root_ended(record: &HostedExecution) -> bool {
    record.is_recorded() && recorded_root_liveness(record) == HostLiveness::DeadOrAbsent
}

pub(crate) fn recorded_on(
    record: &HostedExecution,
    node: Option<&str>,
) -> (HostLiveness, Option<ProcessStamp>) {
    let (observed, root) = recorded_root_on(record, node);
    #[cfg(unix)]
    if observed == HostLiveness::DeadOrAbsent && record.is_recorded() && !record.on_retired_host() {
        let owner = &record.owner;
        use crate::services::agy_acp::relay::launch::Spec;
        return match Spec::children_running(&owner.runtime_root, &record.execution_nonce) {
            Ok(false) => (HostLiveness::DeadOrAbsent, root),
            Ok(true) => (HostLiveness::Live, None),
            Err(_) => (HostLiveness::ProbeError, None),
        };
    }
    (observed, root)
}

pub fn agy_process_ended(record: &HostedExecution) -> bool {
    recorded_liveness(record) == HostLiveness::DeadOrAbsent
}

pub fn working_dir(record: &HostedExecution) -> Option<PathBuf> {
    execution_host(record)?.working_dir()
}

pub fn kept_dir(record: &HostedExecution) -> Option<Option<PathBuf>> {
    execution_host(record)?.kept_dir()
}

#[cfg(unix)]
pub fn keeps_turn_target(record: &HostedExecution) -> bool {
    execution_host(record).is_some()
}

pub async fn execution_alive(record: &HostedExecution) -> bool {
    matches!(execution_ended(record).await, Ok(Some(false)))
}

pub async fn wait_ended(record: &HostedExecution) {
    loop {
        if matches!(execution_ended(record).await, Ok(Some(true))) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

pub fn end_reader(record: &HostedExecution) -> Option<Box<dyn Fn() -> Proof + Send>> {
    let read = recorded_liveness_reader(record)?;
    let expected = record.expected.clone();
    Some(Box::new(move || {
        let live = read();
        let reading = match &expected {
            Some(expected) => reading(expected, live),
            None if live == HostLiveness::DeadOrAbsent => PaneReading::Missing,
            None => PaneReading::Unreadable("no launch evidence".into()),
        };
        let ended = matches!(reading, PaneReading::Missing);
        Proof { reading, ended }
    }))
}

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
pub async fn end_left(record: &HostedExecution) -> Result<(), NotEnded> {
    let Some(core) = CoreExecution::of(record).filter(|core| !core.external) else {
        return Ok(());
    };
    let ended = tokio::task::spawn_blocking(move || core.end_left()).await;
    ended.unwrap_or(Err(NotEnded::Unanswered))
}

pub async fn retire_proven(
    pool: &PgPool,
    row: &HostedObservation,
    record: &HostedExecution,
    proof: &Proof,
) -> Result<Retired, RetireRefusal> {
    #[cfg(unix)]
    if proof.ended {
        let ended = end_left(record).await;
        ended.map_err(|why| RetireRefusal::Changed(format!("{why:?}")))?;
    }
    retire::on_reading(pool, row, record, &proof.reading, proof.ended).await
}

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
    endpoint: HostedEndpointId,
    core: CoreExecution,
    running: HostedPaneEvidence,
}

#[cfg(unix)]
pub fn reader_of(record: &HostedExecution) -> Option<Box<dyn HostedExecutionReader + Send + Sync>> {
    let core = CoreExecution::of(record)?;
    let expected = record.expected.as_ref()?;
    Some(Box::new(CoreReader {
        endpoint: HostedEndpointId::of(&core.at),
        core,
        running: HostedPaneEvidence {
            binding_nonce: Some(expected.binding_nonce.clone()),
            root: Some(expected.root.clone()),
            provider_process: Some(expected.provider_process.clone()),
            agent_session_id: None,
        },
    }))
}

#[cfg(unix)]
impl HostedExecutionReader for CoreReader {
    fn endpoint(&self) -> Option<&HostedEndpointId> {
        Some(&self.endpoint)
    }

    fn read_pane(&self, handle: &str) -> HostedPaneReading {
        if handle != self.core.at.pane_id {
            return HostedPaneReading::Unreadable("not the recorded session".into());
        }
        match reading(&self.core.expected, self.core.liveness()) {
            PaneReading::Present { .. } => HostedPaneReading::Present(self.running.clone()),
            PaneReading::Missing => HostedPaneReading::Missing,
            PaneReading::Unreadable(why) => HostedPaneReading::Unreadable(why),
        }
    }

    fn read_pane_with_peer(&self, handle: &str) -> (HostedPaneReading, Option<ServerWitness>) {
        let peer = self.core.host().server_witness().ok();
        (self.read_pane(handle), peer)
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod session_core_rig_tests;
#[cfg(all(test, unix))]
mod tests;
