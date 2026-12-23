use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::contract::{HerdrTransport, ServerWitness};
use super::model::{HerdrRequest, HerdrSnapshot, supported_herdr_server};
use super::pane_probe::{
    self, ActiveRecord, EvidenceGap, HostOs, ProbeRequest, ProcessOs, active_record,
    codex_transcript, process_cwd,
};
use crate::db::dispatched_sessions::hosted_execution::record::ExpectedExecution;
use crate::domain::session_identity::naming::parse_provider_and_channel_from_tmux_name;
use crate::services::herdr_launch::{HerdrLaunchEndpoint, unplaced::other_launch_marker};
use crate::services::provider::ProviderKind;
use crate::services::session_host::herdr_gate::{pane_processes, residue::snapshot_on};
use crate::services::session_host::herdr_registry::HerdrRegistry;

const PROBE_WINDOW: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProbeRefusal {
    #[error("name one registered herdr endpoint of this node")]
    EndpointUnknown,
    #[error("herdr server is unavailable: {0}")]
    ServerUnavailable(String),
    #[error("herdr server version or protocol is not supported")]
    ServerUnsupported,
    #[error("no such pane")]
    PaneMissing,
    #[error("AgentDesk launched this pane")]
    ManagedPane,
    #[error("the pane does not run one live provider: {0}")]
    ProviderUnverified(String),
    #[error("the provider is not supported for adoption")]
    ProviderUnsupported,
    #[error("the pane's transcript is not proven by its process")]
    TranscriptUnproven,
    #[error("no single live pane runs this session")]
    SessionNotUnique,
}

impl ProbeRefusal {
    pub fn code(&self) -> &'static str {
        match self {
            Self::EndpointUnknown => "endpoint_unknown",
            Self::ServerUnavailable(_) => "herdr_unavailable",
            Self::ServerUnsupported => "herdr_unsupported",
            Self::PaneMissing => "pane_missing",
            Self::ManagedPane => "agentdesk_session",
            Self::ProviderUnverified(_) => "provider_unverified",
            Self::ProviderUnsupported => "provider_unsupported",
            Self::TranscriptUnproven => "transcript_unproven",
            Self::SessionNotUnique => "session_not_unique",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum ExternalTarget<'a> {
    Pane(&'a str),
    Session(&'a str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalSession {
    pub provider: ProviderKind,
    pub pane_id: String,
    pub witness: ServerWitness,
    pub expected: ExpectedExecution,
    pub provider_session_id: String,
    pub transcript: PathBuf,
    pub cwd: PathBuf,
}

pub struct ExternalProbe<'a> {
    pub transport: &'a dyn HerdrTransport,
    pub os: &'a dyn ProcessOs,
    pub next_id: &'a AtomicU64,
    pub nonce: &'a str,
}

impl HerdrRegistry {
    pub fn probe_external(
        &self,
        endpoint_key: Option<&str>,
        wanted: ExternalTarget<'_>,
        nonce: &str,
    ) -> Result<(HerdrLaunchEndpoint, ExternalSession), ProbeRefusal> {
        let mut named = self
            .endpoints
            .iter()
            .filter(|entry| endpoint_key.is_none_or(|key| entry.endpoint.config_key() == key));
        let entry = named.next().ok_or(ProbeRefusal::EndpointUnknown)?;
        if named.next().is_some() {
            return Err(ProbeRefusal::EndpointUnknown);
        }
        let os: &dyn ProcessOs = &HostOs;
        #[cfg(any(test, feature = "test-support"))]
        let os = self.reads.as_ref().map_or(os, |(_, os)| os.as_ref());
        let probe = ExternalProbe {
            transport: &entry.transport,
            os,
            next_id: &std::sync::atomic::AtomicU64::new(1),
            nonce,
        };
        let session = match wanted {
            ExternalTarget::Pane(pane) => probe.pane(pane),
            ExternalTarget::Session(session) => probe.session(session),
        }?;
        let endpoint = HerdrLaunchEndpoint {
            execution_node: entry.endpoint.execution_node().into(),
            config_key: entry.endpoint.config_key().into(),
            socket_addr: entry.endpoint.socket_path().to_string_lossy().into_owned(),
            herdr_session: entry.endpoint.herdr_session().into(),
        };
        Ok((endpoint, session))
    }
}

impl ExternalProbe<'_> {
    pub fn pane(&self, pane_id: &str) -> Result<ExternalSession, ProbeRefusal> {
        let (witness, snapshot) = self.server()?;
        let session = self.inspect(&witness, &snapshot, pane_id)?;
        self.settled(&witness)?;
        Ok(session)
    }

    pub fn session(&self, provider_session_id: &str) -> Result<ExternalSession, ProbeRefusal> {
        let (witness, snapshot) = self.server()?;
        let wanted = provider_session_id.trim().to_lowercase();
        let mut found = snapshot
            .panes
            .iter()
            .filter_map(|pane| self.inspect(&witness, &snapshot, &pane.pane_id).ok())
            .filter(|session| session.provider_session_id == wanted);
        let session = found.next().ok_or(ProbeRefusal::SessionNotUnique)?;
        if found.next().is_some() {
            return Err(ProbeRefusal::SessionNotUnique);
        }
        self.settled(&witness)?;
        Ok(session)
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
        super::contract::working_dir_result(&call, outcome, pane_id)
            .map_err(|_| ProbeRefusal::PaneMissing)?;
        let expected = |provider: &str| {
            let request = ProbeRequest {
                provider,
                nonce: self.nonce,
                external: true,
                launched_at: UNIX_EPOCH,
                witness,
                window: PROBE_WINDOW,
            };
            let read = || pane_processes(self.transport, self.next_id, pane_id);
            pane_probe::probe(&read, self.os, &request).map_err(|gap| match gap {
                EvidenceGap::OtherNonce(_) => ProbeRefusal::ManagedPane,
                gap => ProbeRefusal::ProviderUnverified(format!("{gap:?}")),
            })
        };
        let seen = expected("external")?.provider_process;
        let pid = seen.pid;
        let argv = self
            .os
            .argv(pid)
            .map_err(|_| ProbeRefusal::ProviderUnverified("argv unreadable".into()))?;
        let environ = self
            .os
            .environ(pid)
            .map_err(|_| ProbeRefusal::ProviderUnverified("environment unreadable".into()))?;
        let provider = provider_of(&argv, self.os.exec_path(pid).as_deref())?;
        let cwd = process_cwd(pid).ok_or(ProbeRefusal::TranscriptUnproven)?;
        let home = Home::of(&provider, &environ).ok_or(ProbeRefusal::TranscriptUnproven)?;
        let (provider_session_id, transcript) = match provider {
            ProviderKind::Claude => {
                let started = self
                    .os
                    .start(pid)
                    .map_err(|_| ProbeRefusal::ProviderUnverified("start unreadable".into()))?;
                claude_transcript(pid, started.wall_clock, &argv, &cwd, &home.0)
            }
            _ => codex_transcript(pid, &home.0),
        }
        .ok_or(ProbeRefusal::TranscriptUnproven)?;
        let expected = expected(provider.as_str())?;
        if expected.provider_process != seen {
            return Err(ProbeRefusal::ProviderUnverified("provider replaced".into()));
        }
        Ok(ExternalSession {
            provider,
            pane_id: pane_id.to_owned(),
            witness: witness.clone(),
            expected,
            provider_session_id,
            transcript,
            cwd,
        })
    }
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

fn argv_session(argv: &[String]) -> Option<String> {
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

fn claude_transcript(
    pid: u32,
    started: SystemTime,
    argv: &[String],
    cwd: &Path,
    home: &Path,
) -> Option<(String, PathBuf)> {
    let named = argv_session(argv);
    let session = match active_record(pid, Some(started), home) {
        ActiveRecord::Absent => named?,
        ActiveRecord::Unattributed => return None,
        ActiveRecord::Session(session) => {
            if named.is_some_and(|named| named != session) {
                return None;
            }
            session
        }
    };
    let transcript = crate::services::claude_tui::transcript_tail::claude_transcript_path(
        cwd,
        &session,
        Some(home),
    )
    .ok()?;
    transcript.is_file().then_some((session, transcript))
}
