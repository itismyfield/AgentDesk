use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::time::{Duration, UNIX_EPOCH};

use super::contract::{HerdrTransport, ServerWitness};
use super::model::{HerdrEndpoint, HerdrRequest, HerdrSnapshot, supported_herdr_server};
use super::pane_probe::{
    self, EvidenceGap, HostOs, ProbeRequest, ProcessOs, argv_session, codex_transcript,
    current_conversation, process_cwd,
};
use super::policy::permit::LaunchAdmissionGrant;
use crate::config::session_hosts::ChannelEndpoint;
use crate::config::session_hosts::boot::local_cores;
use crate::db::dispatched_sessions::hosted_execution::{
    ExpectedExecution, HERDR_HOST, HostedLocation,
};
use crate::db::dispatched_sessions::normalized_provider_session;
use crate::domain::session_identity::naming::parse_provider_and_channel_from_tmux_name;
use crate::services::herdr_launch::{HerdrLaunchEndpoint, unplaced::other_launch_marker};
use crate::services::provider::ProviderKind;
use crate::services::session_host::herdr_gate::{pane_processes, residue::snapshot_on};
use crate::services::session_host::herdr_registry::HerdrRegistry;
use crate::services::session_host::registry::{
    core_host, external_execution, names_session, socket_witness,
};
use crate::services::session_host::{HostError, HostKind, HostLiveness, HostSessionRef};

const PROBE_WINDOW: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProbeRefusal {
    #[error("name one registered endpoint of this node")]
    EndpointUnknown,
    #[error("the session host is unavailable: {0}")]
    ServerUnavailable(String),
    #[error("herdr server version or protocol is not supported")]
    ServerUnsupported,
    #[error("no such pane")]
    PaneMissing,
    #[error("AgentDesk launched this pane")]
    ManagedPane,
    #[error("the pane does not run one live provider: {0}")]
    ProviderUnverified(String),
    #[error("the pane runs no provider")]
    ProviderAbsent,
    #[error("the provider is not supported for adoption")]
    ProviderUnsupported,
    #[error("the pane's transcript is not proven by its process")]
    TranscriptUnproven {
        provider: ProviderKind,
        conversation: Option<String>,
    },
    #[error("no single live pane runs this session")]
    SessionNotUnique,
    #[error("another pane may run this session: {0}")]
    SessionUnread(String),
    #[error("herdr policy reader is not running")]
    PolicyUnread,
    #[error("{0}")]
    PolicyUnverified(String),
}

impl ProbeRefusal {
    pub fn code(&self) -> &'static str {
        match self {
            Self::EndpointUnknown => "endpoint_unknown",
            Self::ServerUnavailable(_) => "herdr_unavailable",
            Self::ServerUnsupported => "herdr_unsupported",
            Self::PaneMissing => "pane_missing",
            Self::ManagedPane => "agentdesk_session",
            Self::ProviderUnverified(_) | Self::ProviderAbsent => "provider_unverified",
            Self::ProviderUnsupported => "provider_unsupported",
            Self::TranscriptUnproven { .. } => "transcript_unproven",
            Self::SessionNotUnique | Self::SessionUnread(_) => "session_not_unique",
            Self::PolicyUnread => "unavailable",
            Self::PolicyUnverified(_) => "server_policy_unverified",
        }
    }

    fn may_run(&self, found: &ExternalSession) -> bool {
        match self {
            Self::ProviderUnverified(_) | Self::ServerUnavailable(_) => true,
            Self::TranscriptUnproven {
                provider,
                conversation,
            } => {
                let same = |known: &String| *known == found.provider_session_id;
                *provider == found.provider && conversation.as_ref().is_none_or(same)
            }
            _ => false,
        }
    }
}

type Inspected = Result<ExternalSession, (String, ProbeRefusal)>;

#[derive(Debug, Clone, Copy)]
pub enum ExternalTarget<'a> {
    Pane(&'a str),
    Session(&'a str),
}

impl ExternalTarget<'_> {
    fn among<'l>(
        self,
        mut listed: impl Iterator<Item = &'l str>,
        inspect: impl Fn(&str) -> Result<ExternalSession, ProbeRefusal>,
    ) -> Result<Vec<Inspected>, ProbeRefusal> {
        match self {
            Self::Pane(pane) if listed.any(|it| it == pane) => Ok(vec![Ok(inspect(pane)?)]),
            Self::Pane(_) => Err(ProbeRefusal::PaneMissing),
            Self::Session(session) => {
                let wanted = normalized_provider_session(session);
                let other =
                    |read: &Inspected| matches!(read, Ok(it) if it.provider_session_id != wanted);
                let read = listed.map(|pane| inspect(pane).map_err(|why| (pane.to_owned(), why)));
                Ok(read.filter(|read| !other(read)).collect())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalSession {
    pub provider: ProviderKind,
    pub location: HostedLocation,
    pub witness: ServerWitness,
    pub expected: ExpectedExecution,
    pub provider_session_id: String,
    pub transcript: PathBuf,
    pub cwd: PathBuf,
}

impl ExternalSession {
    pub async fn admitted(
        &self,
        panes: &HerdrRegistry,
        nonce: &str,
    ) -> Result<Option<LaunchAdmissionGrant>, ProbeRefusal> {
        let at = self.location.clone();
        if at.host != HERDR_HOST {
            return Ok(None);
        }
        let endpoint = HerdrLaunchEndpoint {
            execution_node: at.execution_node,
            config_key: at.endpoint_config_key,
            socket_addr: at.socket_addr,
            herdr_session: at.named_session,
        };
        let policy = panes.launch_host().ok_or(ProbeRefusal::PolicyUnread)?;
        let grant = policy.admit_external(&endpoint, nonce, &self.witness).await;
        grant.map(Some).map_err(ProbeRefusal::PolicyUnverified)
    }
}

pub fn find_external(
    panes: &HerdrRegistry,
    endpoint: Option<&str>,
    wanted: ExternalTarget<'_>,
    nonce: &str,
) -> Result<ExternalSession, ProbeRefusal> {
    let may_hold = |kind| match wanted {
        ExternalTarget::Pane(pane) => names_session(kind, pane),
        ExternalTarget::Session(_) => true,
    };
    let panes = may_hold(HostKind::Herdr)
        .then(|| panes.probe_external(endpoint, wanted, nonce))
        .flatten();
    let mut cores = local_cores();
    cores.retain(|core| may_hold(core.host) && endpoint.is_none_or(|key| key == core.key));
    let cores = cores.iter().map(|core| probe_core(core, wanted, nonce));
    let (mut found, mut unread) = (Vec::new(), Vec::new());
    let mut refusal = ProbeRefusal::EndpointUnknown;
    for read in panes.into_iter().chain(cores) {
        refusal = match read {
            Ok(sessions) => {
                for session in sessions {
                    match session {
                        Ok(session) => found.push(session),
                        Err(why) => unread.push(why),
                    }
                }
                ProbeRefusal::SessionNotUnique
            }
            Err(ProbeRefusal::PaneMissing) => ProbeRefusal::PaneMissing,
            Err(refusal) => return Err(refusal),
        };
    }
    let only = found.pop().ok_or(refusal)?;
    if !found.is_empty() {
        return Err(ProbeRefusal::SessionNotUnique);
    }
    match unread.iter().find(|(_, why)| why.may_run(&only)) {
        Some((pane, why)) => Err(ProbeRefusal::SessionUnread(format!("{pane}: {why}"))),
        None => Ok(only),
    }
}

fn probe_core(
    core: &ChannelEndpoint,
    wanted: ExternalTarget<'_>,
    nonce: &str,
) -> Result<Vec<Inspected>, ProbeRefusal> {
    let silent = |why: &dyn std::fmt::Debug| {
        ProbeRefusal::ServerUnavailable(format!("{}: {why:?}", core.key))
    };
    let host = core_host(core.host, &core.socket_path)
        .map_err(|why| silent(&why))?
        .ok_or(ProbeRefusal::EndpointUnknown)?;
    let listed = host.sessions().map_err(|why| silent(&why))?;
    let witness = socket_witness(&core.socket_path).map_err(|why| silent(&why))?;
    wanted.among(listed.iter().map(String::as_str), |handle| {
        let session = HostSessionRef {
            kind: core.host,
            name: handle,
        };
        if host.liveness(session) == HostLiveness::DeadOrAbsent {
            return Err(ProbeRefusal::PaneMissing);
        }
        let location = HostedLocation {
            host: core.host.as_str().into(),
            execution_node: core.execution_node.clone(),
            endpoint_config_key: core.key.clone(),
            socket_addr: core.socket_path.to_string_lossy().into_owned(),
            named_session: handle.into(),
            pane_id: handle.into(),
        };
        let probed =
            |provider: &str| external_execution(host.as_ref(), handle, &witness, (provider, nonce));
        let session = identify(&HostOs, (location, &witness), probed)?;
        match session.provider {
            ProviderKind::Claude => Ok(session),
            _ => Err(ProbeRefusal::ProviderUnsupported),
        }
    })
}

struct HerdrProbe<'a> {
    endpoint: &'a HerdrEndpoint,
    transport: &'a dyn HerdrTransport,
    os: &'a dyn ProcessOs,
    next_id: &'a AtomicU64,
    nonce: &'a str,
}

impl HerdrRegistry {
    fn probe_external(
        &self,
        endpoint_key: Option<&str>,
        wanted: ExternalTarget<'_>,
        nonce: &str,
    ) -> Option<Result<Vec<Inspected>, ProbeRefusal>> {
        let mut named = self
            .endpoints
            .iter()
            .filter(|entry| endpoint_key.is_none_or(|key| entry.endpoint.config_key() == key));
        let entry = named.next()?;
        if named.next().is_some() {
            return Some(Err(ProbeRefusal::EndpointUnknown));
        }
        let os: &dyn ProcessOs = &HostOs;
        #[cfg(any(test, feature = "test-support"))]
        let os = self.reads.as_ref().map_or(os, |(_, os)| os.as_ref());
        let probe = HerdrProbe {
            endpoint: &entry.endpoint,
            transport: &entry.transport,
            os,
            next_id: &std::sync::atomic::AtomicU64::new(1),
            nonce,
        };
        Some(probe.find(wanted))
    }
}

impl HerdrProbe<'_> {
    fn find(&self, wanted: ExternalTarget<'_>) -> Result<Vec<Inspected>, ProbeRefusal> {
        let (witness, snapshot) = self.server()?;
        let panes = snapshot.panes.iter().map(|pane| pane.pane_id.as_str());
        let found = wanted.among(panes, |pane| self.inspect(&witness, &snapshot, pane))?;
        self.settled(&witness)?;
        Ok(found)
    }

    fn server(&self) -> Result<(ServerWitness, HerdrSnapshot), ProbeRefusal> {
        let unavailable =
            |why: &dyn std::fmt::Debug| ProbeRefusal::ServerUnavailable(format!("{why:?}"));
        let witness = self
            .transport
            .server_witness()
            .map_err(|why| unavailable(&why))?;
        let snapshot =
            snapshot_on(self.transport, &witness, self.next_id).map_err(|why| unavailable(&why))?;
        if !supported_herdr_server(&snapshot.version, snapshot.protocol) {
            return Err(ProbeRefusal::ServerUnsupported);
        }
        Ok((witness, snapshot))
    }

    fn settled(&self, witness: &ServerWitness) -> Result<(), ProbeRefusal> {
        match self.transport.server_witness() {
            Ok(now) if now == *witness => Ok(()),
            other => Err(ProbeRefusal::ServerUnavailable(format!("{other:?}"))),
        }
    }

    fn inspect(
        &self,
        witness: &ServerWitness,
        snapshot: &HerdrSnapshot,
        pane_id: &str,
    ) -> Result<ExternalSession, ProbeRefusal> {
        let pane = snapshot
            .panes
            .iter()
            .find(|pane| pane.pane_id == pane_id)
            .ok_or(ProbeRefusal::PaneMissing)?;
        if launched_here(snapshot, &pane.workspace_id, &pane.tab_id) {
            return Err(ProbeRefusal::ManagedPane);
        }
        let request = HerdrRequest::PaneGet {
            pane_id: pane_id.to_owned(),
        };
        let call = super::model::HerdrCall {
            id: format!("adk-adopt-{}", uuid::Uuid::new_v4()),
            request,
        };
        let (outcome, answered) = self.transport.call(&call);
        if answered.as_ref() != Ok(witness) {
            return Err(ProbeRefusal::ServerUnavailable("server changed".into()));
        }
        super::contract::working_dir_result(&call, outcome, pane_id).map_err(|why| match why {
            HostError::Remote { code, .. } if code == "pane_not_found" => ProbeRefusal::PaneMissing,
            why => ProbeRefusal::ServerUnavailable(format!("{why:?}")),
        })?;
        let probed = |provider: &str| {
            let request = ProbeRequest {
                provider,
                nonce: self.nonce,
                external: true,
                root_may_run_it: false,
                launched_at: UNIX_EPOCH,
                witness,
                window: PROBE_WINDOW,
            };
            let read = || pane_processes(self.transport, self.next_id, pane_id);
            pane_probe::probe(&read, self.os, &request)
        };
        let location = HostedLocation {
            host: HERDR_HOST.into(),
            execution_node: self.endpoint.execution_node().into(),
            endpoint_config_key: self.endpoint.config_key().into(),
            socket_addr: self.endpoint.socket_path().to_string_lossy().into_owned(),
            named_session: self.endpoint.herdr_session().into(),
            pane_id: pane_id.into(),
        };
        identify(self.os, (location, witness), probed)
    }
}

fn identify(
    os: &dyn ProcessOs,
    (location, witness): (HostedLocation, &ServerWitness),
    probed: impl Fn(&str) -> Result<ExpectedExecution, EvidenceGap>,
) -> Result<ExternalSession, ProbeRefusal> {
    let expected = |provider: &str| {
        probed(provider).map_err(|gap| match gap {
            EvidenceGap::OtherNonce(_) => ProbeRefusal::ManagedPane,
            EvidenceGap::NoneYet => ProbeRefusal::ProviderAbsent,
            gap => ProbeRefusal::ProviderUnverified(format!("{gap:?}")),
        })
    };
    let seen = expected("external")?.provider_process;
    let pid = seen.pid;
    let argv = os
        .argv(pid)
        .map_err(|_| ProbeRefusal::ProviderUnverified("argv unreadable".into()))?;
    let environ = os
        .environ(pid)
        .map_err(|_| ProbeRefusal::ProviderUnverified("environment unreadable".into()))?;
    let provider = provider_of(&argv, os.exec_path(pid).as_deref())?;
    let (provider_session_id, transcript, cwd, _) =
        conversation(os, pid, &provider, &argv, &environ)?;
    let expected = expected(provider.as_str())?;
    if expected.provider_process != seen {
        return Err(ProbeRefusal::ProviderUnverified("provider replaced".into()));
    }
    Ok(ExternalSession {
        provider,
        location,
        witness: witness.clone(),
        expected,
        provider_session_id,
        transcript,
        cwd,
    })
}

fn conversation(
    os: &dyn ProcessOs,
    pid: u32,
    provider: &ProviderKind,
    argv: &[String],
    environ: &[String],
) -> Result<(String, PathBuf, PathBuf, PathBuf), ProbeRefusal> {
    let unproven = |conversation| ProbeRefusal::TranscriptUnproven {
        provider: provider.clone(),
        conversation,
    };
    let cwd = process_cwd(pid).ok_or_else(|| unproven(None))?;
    let home = Home::of(provider, environ).ok_or_else(|| unproven(None))?;
    let (provider_session_id, transcript) = match provider {
        ProviderKind::Claude => {
            let session = current_conversation(os, "claude", pid, &home.0);
            let session = session.ok_or_else(|| unproven(None))?;
            let transcript = claude_transcript(&session, argv, &cwd, &home.0);
            let transcript = transcript.ok_or_else(|| unproven(Some(session.clone())))?;
            (session, transcript)
        }
        _ => codex_transcript(pid, &home.0).ok_or_else(|| unproven(None))?,
    };
    Ok((provider_session_id, transcript, cwd, home.0))
}

pub fn caller(
    mut pid: u32,
    binding: bool,
) -> Result<(ProviderKind, crate::domain::host_observation::EffortResume), ProbeRefusal> {
    use crate::domain::host_observation::{EffortResume, OriginalSession, ProcessStamp};
    let absent = |_| ProbeRefusal::ProviderAbsent;
    while pid > 1 {
        pid = HostOs.parent(pid).map_err(absent)?;
        let exec = HostOs.exec_path(pid);
        let argv = HostOs.argv(pid).unwrap_or_default();
        let Ok(provider) = provider_of(&argv[..argv.len().min(1)], exec.as_deref()) else {
            continue;
        };
        let start = HostOs.start(pid).map_err(absent)?.identity;
        let env = HostOs.environ(pid).map_err(absent)?;
        if binding
            && env
                .iter()
                .any(|s| s.starts_with("AGENTDESK_BINDING_CONTEXT="))
        {
            return Err(ProbeRefusal::ManagedPane);
        }
        let (native_session, path, cwd, home) = conversation(&HostOs, pid, &provider, &[], &env)?;
        let process = ProcessStamp {
            pid,
            start: pane_probe::start_text(start),
        };
        if pane_probe::process_ended(&HostOs, &process) != Ok(false) {
            return Err(ProbeRefusal::ProviderAbsent);
        }
        let node =
            crate::config::session_hosts::local_node().ok_or(ProbeRefusal::EndpointUnknown)?;
        let original = Some(Box::new(OriginalSession {
            process,
            path,
            cwd,
            home,
            node,
        }));
        return Ok((
            provider,
            EffortResume {
                original,
                native_session,
                retired_nonce: String::new(),
                required: true,
                operation: uuid::Uuid::new_v4().to_string(),
            },
        ));
    }
    Err(ProbeRefusal::ProviderUnsupported)
}

fn launched_here(snapshot: &HerdrSnapshot, workspace_id: &str, tab_id: &str) -> bool {
    let managed = |label: &str| {
        other_launch_marker("", label) || parse_provider_and_channel_from_tmux_name(label).is_some()
    };
    let workspaces = snapshot.workspaces.as_deref().unwrap_or_default();
    workspaces
        .iter()
        .filter(|workspace| workspace.workspace_id == workspace_id)
        .any(|workspace| workspace.launch_token().is_some() || managed(&workspace.label))
        || snapshot
            .tabs
            .iter()
            .flatten()
            .any(|tab| tab.tab_id == tab_id && managed(&tab.label))
}

fn provider_of(argv: &[String], exec: Option<&str>) -> Result<ProviderKind, ProbeRefusal> {
    let named = |path: &str| {
        Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .map(|name| name.trim_end_matches(".js").to_owned())
    };
    let names: BTreeSet<_> = argv
        .iter()
        .take(2)
        .map(String::as_str)
        .chain(exec)
        .filter_map(named)
        .collect();
    match (names.contains("claude"), names.contains("codex")) {
        (true, false) => Ok(ProviderKind::Claude),
        (false, true) => Ok(ProviderKind::Codex),
        _ => Err(ProbeRefusal::ProviderUnsupported),
    }
}

struct Home(PathBuf);

impl Home {
    fn of(provider: &ProviderKind, environ: &[String]) -> Option<Self> {
        let value = |key: &str| {
            environ
                .iter()
                .find_map(|entry| entry.strip_prefix(key)?.strip_prefix('='))
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let (key, directory) = match provider {
            ProviderKind::Claude => ("CLAUDE_CONFIG_DIR", ".claude"),
            _ => ("CODEX_HOME", ".codex"),
        };
        value(key)
            .or_else(|| Some(value("HOME")?.join(directory)))
            .filter(|path| path.is_absolute())
            .map(Self)
    }
}

fn claude_transcript(session: &str, argv: &[String], cwd: &Path, home: &Path) -> Option<PathBuf> {
    if argv_session(argv).is_some_and(|named| named != session) {
        return None;
    }
    let transcript = crate::services::claude_tui::transcript_tail::claude_transcript_path(
        cwd,
        session,
        Some(home),
    )
    .ok()?;
    transcript.is_file().then_some(transcript)
}

pub fn changed(channel: u64, provider: &str) -> bool {
    let Some(intent) = crate::services::session_host::thread_host::registration(channel) else {
        return false;
    };
    let Some(at) = intent.original else {
        return false;
    };
    pane_probe::process_ended(&HostOs, &at.process) == Ok(false)
        && current_conversation(&HostOs, provider, at.process.pid, &at.home)
            .is_some_and(|now| now != intent.native_session)
}

pub async fn available(channel: u64, provider: &str) -> bool {
    let Some(intent) = crate::services::session_host::thread_host::registration(channel) else {
        return true;
    };
    let Some(at) = intent.original else {
        return false;
    };
    if !at.path.is_file() || pane_probe::process_ended(&HostOs, &at.process) != Ok(true) {
        return false;
    }
    if provider == "claude" {
        return crate::services::session_resume::background::listed(
            &intent.native_session,
            Some(channel),
            "",
            Some(at.home),
        )
        .await
            == Some(false);
    }
    let mut list = tokio::process::Command::new("lsof");
    list.args(["-nP", "-t", "--"])
        .arg(at.path)
        .kill_on_drop(true);
    let Ok(Ok(read)) = tokio::time::timeout(PROBE_WINDOW, list.output()).await else {
        return false;
    };
    read.stderr.is_empty()
        && (read.status.code() == Some(1) && read.stdout.is_empty()
            || read.status.success()
                && String::from_utf8_lossy(&read.stdout)
                    .lines()
                    .all(|p| p.parse() == Ok(std::process::id())))
}
