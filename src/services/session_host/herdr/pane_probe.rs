//! Which process in a launched Herdr pane is the provider, from reads alone: the one
//! foreground child of the root shell whose exec-time environment names the launch's nonce.
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::contract::{ForegroundProcesses, ServerWitness, Witnessed};
use super::observe::RestoreUnverified;
use super::provenance::{self, ProcessStart, StartIdentity};
use crate::db::dispatched_sessions::hosted_execution::{ExpectedExecution, ProcessStamp};
use crate::services::codex_tui::rollout_index::read_rollout_session_meta;
use crate::services::herdr_launch::HERDR_PROVIDER_ENV;
use crate::services::tui_prompt_dedupe::binding_context::{
    SpawnNonceMarker, context_names_execution, stored_spawn_nonce,
};

/// How long a new pane is watched for its provider process, and how often.
pub const PROVIDER_WINDOW: Duration = Duration::from_secs(15);
pub(crate) const PROVIDER_POLL: Duration = Duration::from_millis(200);
/// A Linux start reads up to a second early.
pub const START_SLACK: Duration = Duration::from_secs(1);
const CONTEXT_ENV: &str = "AGENTDESK_BINDING_CONTEXT=";

/// Why a pane reading is not launch evidence; nothing is stored for any of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvidenceGap {
    UnknownEndpoint,
    /// The pane read failed or answered off-contract.
    ReadFailed(String),
    NoRoot,
    Unreported,
    /// A reading came from another server than the one the launch was sent to.
    ServerChanged,
    /// No foreground child of the root shell when the window closed.
    NoneYet,
    /// Several foreground children of the root shell when the window closed; a login-startup
    /// pipeline runs several for a moment, so it is read again until then.
    Ambiguous(Vec<u32>),
    /// A process's parent or start could not be read.
    ProcessUnreadable(u32),
    StartedBeforeLaunch,
    EnvUnreadable,
    NonceMissing,
    /// The environment names another execution's binding context, or one that does not check.
    OtherNonce(String),
    /// The provider sees a Herdr variable outside the pane identity keys.
    HerdrEnvPresent(String),
    /// The root shell or provider changed between the readings.
    Replaced,
    /// The evidence was read but not stored on this nonce's Pending row.
    NotRecorded(String),
}

impl EvidenceGap {
    /// A gap a slow read or a short-lived pane process leaves; the next whole reading may not
    /// have it. A changed server, nonce or process never counts.
    pub(crate) fn transient(&self) -> bool {
        matches!(
            self,
            Self::ReadFailed(_)
                | Self::Unreported
                | Self::NoneYet
                | Self::Ambiguous(_)
                | Self::ProcessUnreadable(_)
                | Self::EnvUnreadable
        )
    }
}

/// One `pane.process_info` reading: root shell and foreground pids, and who answered.
pub(crate) type PaneProcesses = (
    Result<(Option<u32>, ForegroundProcesses), String>,
    Witnessed,
);

/// OS reads of another process; tests inject a fake.
pub trait ProcessOs: Send + Sync {
    #[cfg(unix)]
    fn has_children(&self, _pid: u32) -> Result<bool, RestoreUnverified> {
        Err(RestoreUnverified::ProcessUnreadable)
    }
    #[cfg(unix)]
    fn descendants(
        &self,
        _: u32,
    ) -> Result<std::collections::BTreeMap<u32, u32>, RestoreUnverified> {
        Err(RestoreUnverified::ProcessUnreadable)
    }
    #[cfg(unix)]
    fn argv(&self, _: u32) -> Result<Vec<String>, RestoreUnverified> {
        Err(RestoreUnverified::ProcessUnreadable)
    }
    fn exists(&self, _pid: u32) -> Result<bool, RestoreUnverified> {
        Err(RestoreUnverified::ProcessUnreadable)
    }
    fn parent(&self, pid: u32) -> Result<u32, RestoreUnverified>;
    fn start(&self, pid: u32) -> Result<ProcessStart, RestoreUnverified>;
    fn environ(&self, pid: u32) -> Result<Vec<String>, RestoreUnverified>;
    fn exec_path(&self, pid: u32) -> Option<String>;
    /// When this host booted; no process that started before it can still run.
    fn boot_time(&self) -> Option<StartIdentity> {
        provenance::boot_time()
    }
}

/// Absence is separate evidence from failure to read a process start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordedProcess {
    ExactAlive,
    ProvenAbsent,
    Replaced,
    Unreadable,
}

pub(crate) fn recorded_process(os: &dyn ProcessOs, stamp: &ProcessStamp) -> RecordedProcess {
    match os.exists(stamp.pid) {
        Ok(false) => RecordedProcess::ProvenAbsent,
        Ok(true) => match os.start(stamp.pid) {
            Ok(start) if start_text(start.identity) == stamp.start => RecordedProcess::ExactAlive,
            Ok(_) => RecordedProcess::Replaced,
            Err(_) => RecordedProcess::Unreadable,
        },
        Err(_) => RecordedProcess::Unreadable,
    }
}

/// `stamp`'s process is gone: proven absent, or its pid runs another process and it started
/// before `rebooted`. Else the reading that kept it.
pub(crate) fn original_gone(
    os: &dyn ProcessOs,
    stamp: &ProcessStamp,
    rebooted: Option<StartIdentity>,
) -> Result<(), RecordedProcess> {
    let read = recorded_process(os, stamp);
    let gone = match read {
        RecordedProcess::ProvenAbsent => true,
        RecordedProcess::Replaced => rebooted.is_some_and(|boot| started_before(stamp, boot)),
        RecordedProcess::ExactAlive | RecordedProcess::Unreadable => false,
    };
    if gone { Ok(()) } else { Err(read) }
}

fn started_before(stamp: &ProcessStamp, boot: StartIdentity) -> bool {
    let StartIdentity::Darwin { seconds, micros } = boot else {
        return false;
    };
    let recorded = stamp
        .start
        .strip_prefix("darwin:")
        .and_then(|t| t.split_once('.'));
    match recorded.map(|(s, us)| (s.parse::<u64>(), us.parse::<u64>())) {
        Some((Ok(s), Ok(us))) => (s, us) < (seconds, micros),
        _ => false,
    }
}

pub(crate) struct HostOs;

/// Foreground information alone misses suspended or background children of a shell.
#[cfg(unix)]
fn process_parents() -> Result<std::collections::HashMap<u32, u32>, RestoreUnverified> {
    use crate::services::process;
    use std::process::{Command, Stdio};
    let unreadable = RestoreUnverified::ProcessUnreadable;
    let mut command = Command::new("/bin/ps");
    command
        .args(["-eo", "pid=,ppid="])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    process::configure_child_process_group(&mut command);
    let child = command.spawn().map_err(|_| unreadable)?;
    let output =
        process::wait_with_output_timeout(child, Duration::from_secs(2), "Herdr shell children")
            .map_err(|_| unreadable)?;
    if !output.status.success() || output.stdout.len() > 4 * 1024 * 1024 {
        return Err(unreadable);
    }
    let processes = std::str::from_utf8(&output.stdout).map_err(|_| unreadable)?;
    let mut parents = std::collections::HashMap::new();
    for line in processes.lines() {
        let mut fields = line.split_whitespace().map(str::parse::<u32>);
        let (Some(Ok(pid)), Some(Ok(parent)), None) = (fields.next(), fields.next(), fields.next())
        else {
            return Err(unreadable);
        };
        if parents.insert(pid, parent).is_some() {
            return Err(unreadable);
        }
    }
    Ok(parents)
}

impl ProcessOs for HostOs {
    #[cfg(unix)]
    fn has_children(&self, pid: u32) -> Result<bool, RestoreUnverified> {
        let parents = process_parents()?;
        if !parents.contains_key(&pid) {
            return Err(RestoreUnverified::ProcessUnreadable);
        }
        Ok(parents
            .iter()
            .any(|(&child, &parent)| child != pid && parent == pid))
    }
    #[cfg(unix)]
    fn descendants(
        &self,
        root: u32,
    ) -> Result<std::collections::BTreeMap<u32, u32>, RestoreUnverified> {
        use std::collections::{BTreeMap, HashMap};
        let parents = process_parents()?;
        if !parents.contains_key(&root) {
            return Err(RestoreUnverified::ProcessUnreadable);
        }
        let mut by_parent = HashMap::<u32, Vec<u32>>::new();
        for (pid, parent) in parents {
            by_parent.entry(parent).or_default().push(pid);
        }
        let mut descendants = BTreeMap::new();
        let mut pending = vec![root];
        while let Some(parent) = pending.pop() {
            for pid in by_parent.remove(&parent).into_iter().flatten() {
                if pid == root || descendants.insert(pid, parent).is_some() {
                    return Err(RestoreUnverified::ProcessUnreadable);
                }
                pending.push(pid);
            }
        }
        Ok(descendants)
    }
    #[cfg(unix)]
    fn argv(&self, pid: u32) -> Result<Vec<String>, RestoreUnverified> {
        provenance::process_argv(pid)
    }
    fn exists(&self, pid: u32) -> Result<bool, RestoreUnverified> {
        #[cfg(unix)]
        {
            let pid = i32::try_from(pid)
                .ok()
                .filter(|pid| *pid > 0)
                .ok_or(RestoreUnverified::ProcessUnreadable)?;
            // Signal zero tests existence and permissions; it never sends a termination signal.
            let result = unsafe { libc::kill(pid, 0) };
            if result == 0 {
                return Ok(true);
            }
            match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::ESRCH) => Ok(false),
                _ => Err(RestoreUnverified::ProcessUnreadable),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = pid;
            Err(RestoreUnverified::PlatformUnsupported)
        }
    }

    fn parent(&self, pid: u32) -> Result<u32, RestoreUnverified> {
        provenance::process_parent(pid)
    }

    fn start(&self, pid: u32) -> Result<ProcessStart, RestoreUnverified> {
        provenance::process_start(pid)
    }

    fn environ(&self, pid: u32) -> Result<Vec<String>, RestoreUnverified> {
        provenance::process_environ(pid)
    }

    fn exec_path(&self, pid: u32) -> Option<String> {
        provenance::process_exec_path(pid)
    }
}

impl ServerWitness {
    pub fn identity_text(&self) -> String {
        let start = start_text(self.start);
        format!("{}#{}#{start}", self.socket.display(), self.pid)
    }
}

pub(crate) fn stored_nonce_exists(logical_key: &str) -> Result<bool, EvidenceGap> {
    match stored_spawn_nonce(logical_key) {
        SpawnNonceMarker::Absent => Ok(false),
        SpawnNonceMarker::Known(_) => Ok(true),
        SpawnNonceMarker::Unreadable => Err(EvidenceGap::NonceMissing),
    }
}

enum ActiveRecord {
    Absent,
    Unattributed,
    Session(String),
}

fn active_record(pid: u32, started: SystemTime, home: &Path) -> ActiveRecord {
    let bytes = match std::fs::read(home.join("sessions").join(format!("{pid}.json"))) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return ActiveRecord::Absent,
        Err(_) => return ActiveRecord::Unattributed,
    };
    let session = || {
        let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        let own = value["pid"].as_u64() == Some(u64::from(pid));
        let written = UNIX_EPOCH + Duration::from_millis(value["startedAt"].as_u64()?);
        let current = written + START_SLACK >= started;
        let session = uuid::Uuid::parse_str(value["sessionId"].as_str()?).ok()?;
        (own && current).then(|| session.to_string())
    };
    session().map_or(ActiveRecord::Unattributed, ActiveRecord::Session)
}

pub(crate) fn current_conversation(
    os: &dyn ProcessOs,
    provider: &str,
    pid: u32,
    home: &Path,
) -> Option<String> {
    match provider {
        "claude" => match active_record(pid, os.start(pid).ok()?.wall_clock, home) {
            ActiveRecord::Absent => argv_session(&os.argv(pid).ok()?),
            ActiveRecord::Unattributed => None,
            ActiveRecord::Session(session) => Some(session),
        },
        _ => codex_transcript(pid, home).map(|(session, _)| session),
    }
}

pub(super) fn argv_session(argv: &[String]) -> Option<String> {
    let mut sessions = BTreeSet::new();
    let mut args = argv.iter().skip(1).peekable();
    while let Some(arg) = args.next() {
        if arg == "--fork-session" {
            return None;
        }
        let value = ["--session-id", "--resume", "-r"].iter().find_map(|flag| {
            match arg.strip_prefix(flag) {
                Some("") => args.peek().map(|value| value.as_str()),
                Some(rest) => rest.strip_prefix('='),
                None => None,
            }
        });
        if let Some(session) = value.and_then(|value| uuid::Uuid::parse_str(value).ok()) {
            sessions.insert(session.to_string());
        }
    }
    (sessions.len() == 1).then(|| sessions.pop_first())?
}

pub(super) fn codex_transcript(pid: u32, home: &Path) -> Option<(String, PathBuf)> {
    let sessions = std::fs::canonicalize(home.join("sessions")).ok()?;
    let rollouts: BTreeSet<PathBuf> = open_files(pid)?
        .into_iter()
        .filter(|path| path.starts_with(&sessions))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(".jsonl"))
        })
        .collect();
    let mut parents = rollouts.into_iter().filter_map(|path| {
        let meta = read_rollout_session_meta(&path).filter(|meta| !meta.is_subagent())?;
        let session = uuid::Uuid::parse_str(meta.id.as_deref()?).ok()?;
        Some((session.to_string(), path))
    });
    let parent = parents.next()?;
    parents.next().is_none().then_some(parent)
}

#[cfg(target_os = "linux")]
pub(super) fn process_cwd(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

#[cfg(target_os = "linux")]
fn open_files(pid: u32) -> Option<Vec<PathBuf>> {
    let entries = std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
    Some(
        entries
            .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
            .collect(),
    )
}

#[cfg(not(target_os = "linux"))]
pub(super) fn process_cwd(pid: u32) -> Option<PathBuf> {
    lsof_names(pid, &["-d", "cwd"])?.pop()
}

#[cfg(not(target_os = "linux"))]
fn open_files(pid: u32) -> Option<Vec<PathBuf>> {
    lsof_names(pid, &[])
}

#[cfg(not(target_os = "linux"))]
fn lsof_names(pid: u32, extra: &[&str]) -> Option<Vec<PathBuf>> {
    use crate::services::process;
    use std::process::{Command, Stdio};
    let mut command = Command::new("lsof");
    command
        .args(["-nP", "-a", "-p", &pid.to_string(), "-Fn"])
        .args(extra)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    process::configure_child_process_group(&mut command);
    let child = command.spawn().ok()?;
    let output =
        process::wait_with_output_timeout(child, Duration::from_secs(5), "external session files")
            .ok()?;
    let listed = String::from_utf8(output.stdout).ok()?;
    Some(
        listed
            .lines()
            .filter_map(|line| line.strip_prefix('n'))
            .map(PathBuf::from)
            .collect(),
    )
}

pub(crate) struct ProbeRequest<'a> {
    pub provider: &'a str,
    pub nonce: &'a str,
    pub external: bool,
    /// No process that started before this can be the launch's provider.
    pub launched_at: SystemTime,
    /// The server the launch was sent to; every pane reading must come from it.
    pub witness: &'a ServerWitness,
    pub window: Duration,
}

/// The stored text of a process start; equal text is the same start.
pub fn start_text(start: StartIdentity) -> String {
    match start {
        StartIdentity::Darwin { seconds, micros } => format!("darwin:{seconds}.{micros:06}"),
        StartIdentity::LinuxTicks(ticks) => format!("linux-ticks:{ticks}"),
    }
}

/// What one reading of a pane runs, before anyone judges whose it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneOccupant {
    /// The root shell alone in the foreground.
    LoneShell {
        root: ProcessStamp,
        root_started: SystemTime,
    },
    /// The one foreground child of the root shell, whose environment names one binding context.
    Provider {
        root: ProcessStamp,
        root_started: SystemTime,
        context: std::path::PathBuf,
    },
    Unreadable(String),
}

/// The pane's occupant from one reading `witness`'s server gave; nothing is written.
pub(crate) fn occupant(
    reading: PaneProcesses,
    os: &dyn ProcessOs,
    witness: &ServerWitness,
) -> PaneOccupant {
    let unreadable = |why: &dyn std::fmt::Debug| PaneOccupant::Unreadable(format!("{why:?}"));
    let (root, listed) = match from_server(reading, witness) {
        Ok(read) => read,
        Err(gap) => return unreadable(&gap),
    };
    let started = match os.start(root) {
        Ok(start) => start,
        Err(why) => return unreadable(&why),
    };
    let stamp = ProcessStamp {
        pid: root,
        start: start_text(started.identity),
    };
    if !listed.is_empty() && listed.iter().all(|pid| *pid == root) {
        return PaneOccupant::LoneShell {
            root: stamp,
            root_started: started.wall_clock,
        };
    }
    let provider = match root_child(root, listed, os) {
        Ok(provider) => provider,
        Err(gap) => return unreadable(&gap),
    };
    let Some(environ) = os
        .environ(provider)
        .ok()
        .filter(|entries| !entries.is_empty())
    else {
        return unreadable(&EvidenceGap::EnvUnreadable);
    };
    if let Some(entry) = forbidden_herdr_env(&environ) {
        return unreadable(&EvidenceGap::HerdrEnvPresent(entry.clone()));
    }
    let contexts: Vec<&str> = environ
        .iter()
        .filter_map(|entry| entry.strip_prefix(CONTEXT_ENV))
        .collect();
    match contexts.as_slice() {
        [context] => PaneOccupant::Provider {
            root: stamp,
            root_started: started.wall_clock,
            context: context.into(),
        },
        [] => unreadable(&EvidenceGap::NonceMissing),
        _ => unreadable(&"several binding contexts"),
    }
}

/// Root shell and provider of the pane `read` reports, as launch evidence, or why not. Each
/// attempt is the whole proof; a gap a shell-startup child can cause is read again in the window.
pub(crate) fn verify_expected(
    now: &ExpectedExecution,
    root: (u32, &str),
    process: (u32, &str),
) -> Result<(), &'static str> {
    if (now.root.pid, now.root.start.as_str()) != root {
        return Err("root replaced");
    }
    if (
        now.provider_process.pid,
        now.provider_process.start.as_str(),
    ) != process
    {
        return Err("provider replaced");
    }
    Ok(())
}

pub(crate) fn probe(
    read: &dyn Fn() -> PaneProcesses,
    os: &dyn ProcessOs,
    request: &ProbeRequest,
) -> Result<ExpectedExecution, EvidenceGap> {
    let deadline = Instant::now() + request.window;
    loop {
        match attempt(read, os, request) {
            Err(gap) if before_provider(&gap) && Instant::now() + PROVIDER_POLL < deadline => {
                thread::sleep(PROVIDER_POLL);
            }
            result => return result,
        }
    }
}

/// Gaps from an unreported foreground list or root-shell startup children, before the
/// launch command execs with its binding context.
fn before_provider(gap: &EvidenceGap) -> bool {
    matches!(
        gap,
        EvidenceGap::Unreported
            | EvidenceGap::NoneYet
            | EvidenceGap::Ambiguous(_)
            | EvidenceGap::ProcessUnreadable(_)
            | EvidenceGap::Replaced
            | EvidenceGap::EnvUnreadable
            | EvidenceGap::NonceMissing
    )
}

fn attempt(
    read: &dyn Fn() -> PaneProcesses,
    os: &dyn ProcessOs,
    request: &ProbeRequest,
) -> Result<ExpectedExecution, EvidenceGap> {
    let (root, provider) = candidate(read(), os, request.witness)?;
    let (root_start, provider_start) = still_running(read, os, request.witness, root, provider)?;
    if provider_start.wall_clock + START_SLACK < request.launched_at {
        return Err(EvidenceGap::StartedBeforeLaunch);
    }
    check_environment(os, request, provider)?;
    let again = still_running(read, os, request.witness, root, provider)?;
    if (again.0.identity, again.1.identity) != (root_start.identity, provider_start.identity) {
        return Err(EvidenceGap::Replaced);
    }
    let exec = os.exec_path(provider).unwrap_or_else(|| "?".into());
    let stamp = |pid, start: ProcessStart| ProcessStamp {
        pid,
        start: start_text(start.identity),
    };
    Ok(ExpectedExecution {
        binding_provider: request.provider.to_string(),
        binding_nonce: request.nonce.to_string(),
        root: stamp(root, root_start),
        provider_process: stamp(provider, provider_start),
        provenance: match request.external {
            true => format!("external_adoption:ppid+env;exec={exec}"),
            false => format!("herdr_launch:ppid+env;exec={exec}"),
        },
    })
}

/// The provider is the foreground process whose OS parent is the root shell; the provider's
/// own children share its process group, so "not the shell" alone would name several.
fn candidate(
    reading: PaneProcesses,
    os: &dyn ProcessOs,
    witness: &ServerWitness,
) -> Result<(u32, u32), EvidenceGap> {
    let (root, listed) = from_server(reading, witness)?;
    root_child(root, listed, os).map(|provider| (root, provider))
}

/// The one foreground process whose OS parent is `root`.
fn root_child(root: u32, listed: Vec<u32>, os: &dyn ProcessOs) -> Result<u32, EvidenceGap> {
    let mut children = Vec::new();
    let mut unreadable = None;
    for pid in listed.into_iter().filter(|pid| *pid != root) {
        match os.parent(pid) {
            Ok(parent) if parent == root => children.push(pid),
            Ok(_) => {}
            Err(_) if os.exists(pid) == Ok(false) => {}
            Err(_) => unreadable = unreadable.or(Some(pid)),
        }
    }
    match (children.as_slice(), unreadable) {
        ([_, _, ..], _) => Err(EvidenceGap::Ambiguous(children)),
        ([provider], None) => Ok(*provider),
        (_, Some(pid)) => Err(EvidenceGap::ProcessUnreadable(pid)),
        ([], None) => Err(EvidenceGap::NoneYet),
    }
}

/// Root shell and foreground pids of a reading the launch's server gave.
fn from_server(
    (result, answered): PaneProcesses,
    witness: &ServerWitness,
) -> Result<(u32, Vec<u32>), EvidenceGap> {
    let (root, foreground) = result.map_err(EvidenceGap::ReadFailed)?;
    if answered.as_ref() != Ok(witness) {
        return Err(EvidenceGap::ServerChanged);
    }
    let root = root.ok_or(EvidenceGap::NoRoot)?;
    match foreground {
        ForegroundProcesses::Listed(pids) => Ok((root, pids)),
        ForegroundProcesses::Unreported => Err(EvidenceGap::Unreported),
    }
}

/// A fresh reading still shows the pair in the pane; their starts, read after it.
fn still_running(
    read: &dyn Fn() -> PaneProcesses,
    os: &dyn ProcessOs,
    witness: &ServerWitness,
    root: u32,
    provider: u32,
) -> Result<(ProcessStart, ProcessStart), EvidenceGap> {
    let (shell, listed) = from_server(read(), witness)?;
    if shell != root || !listed.contains(&provider) {
        return Err(EvidenceGap::Replaced);
    }
    let start = |pid| {
        os.start(pid)
            .map_err(|_| EvidenceGap::ProcessUnreadable(pid))
    };
    Ok((start(root)?, start(provider)?))
}

fn forbidden_herdr_env(environ: &[String]) -> Option<&String> {
    let (identity_keys, _) = HERDR_PROVIDER_ENV;
    environ.iter().find(|entry| {
        entry.starts_with("HERDR_")
            && !entry
                .split_once('=')
                .is_some_and(|(key, _)| identity_keys.contains(&key))
    })
}

/// The provider's exec-time environment names its binding context and may carry pane identity.
fn check_environment(
    os: &dyn ProcessOs,
    request: &ProbeRequest,
    provider: u32,
) -> Result<(), EvidenceGap> {
    let environ = os
        .environ(provider)
        .ok()
        .filter(|entries| !entries.is_empty())
        .ok_or(EvidenceGap::EnvUnreadable)?;
    let paths: Vec<&str> = environ
        .iter()
        .filter_map(|entry| entry.strip_prefix(CONTEXT_ENV))
        .collect();
    if request.external {
        return match paths.as_slice() {
            [] => Ok(()),
            _ => Err(EvidenceGap::OtherNonce(
                "an AgentDesk binding context".into(),
            )),
        };
    }
    let path = match paths.as_slice() {
        [] => return Err(EvidenceGap::NonceMissing),
        [path] => Path::new(path),
        _ => return Err(EvidenceGap::OtherNonce("several binding contexts".into())),
    };
    context_names_execution(request.provider, request.nonce, path)
        .map_err(EvidenceGap::OtherNonce)?;
    if let Some(entry) = forbidden_herdr_env(&environ) {
        let key = entry.split('=').next().unwrap_or(entry);
        return Err(EvidenceGap::HerdrEnvPresent(key.to_string()));
    }
    Ok(())
}

/// The fake OS and launch context the probe tests and the herdr socket rig share (KRX-TS).
#[cfg(any(test, feature = "test-support"))]
#[path = "pane_probe_support.rs"]
pub mod test_support;

#[cfg(test)]
#[path = "pane_probe_tests.rs"]
pub(crate) mod tests;
