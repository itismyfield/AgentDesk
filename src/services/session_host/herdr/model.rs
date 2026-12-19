//! Typed Herdr socket API subset (schema protocol 22 / schema_version 1) and
//! the observation model the adapter projects into host results.
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::session_hosts::EndpointMode;

use crate::services::session_host::model::{HostError, HostKind, HostLiveness, HostPresence};

pub const HERDR_PROTOCOL: u32 = 22;
pub(crate) const ENDPOINT_MISSING: &str = "endpoint_missing";
pub(crate) const LAUNCH_TOKEN: &str = "adk_launch";
/// Oldest release whose restore-on-start behavior was measured; protocol 22 alone cannot tell
/// 0.9.0 from 0.9.3, so older releases of the same protocol stay refused.
pub(crate) const MIN_HERDR_VERSION: [u64; 3] = [0, 9, 3];

/// The one server gate for the user-default peer and E7: our protocol and a stable
/// `MAJOR.MINOR.PATCH` release at or above the minimum. Pre-release or unreadable versions fail.
pub fn supported_herdr_server(version: &str, protocol: u32) -> bool {
    protocol == HERDR_PROTOCOL && stable_release(version).is_some_and(|v| v >= MIN_HERDR_VERSION)
}

fn stable_release(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.split('.');
    let mut release = [0; 3];
    for slot in &mut release {
        let part = parts.next()?;
        let canonical = !part.is_empty()
            && part.bytes().all(|byte| byte.is_ascii_digit())
            && (part == "0" || !part.starts_with('0'));
        *slot = canonical.then(|| part.parse().ok()).flatten()?;
    }
    parts.next().is_none().then_some(release)
}

fn endpoint_missing() -> HostError {
    HostError::Unsupported(HostKind::Herdr, ENDPOINT_MISSING)
}

/// Where Herdr panes live. Every field is explicit; there is no default socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HerdrEndpoint {
    execution_node: String,
    config_key: String,
    socket_path: PathBuf,
    herdr_session: String,
    /// Directory of the dedicated server's own config; without it E7 never reads Off.
    herdr_home: Option<PathBuf>,
    mode: EndpointMode,
}

impl HerdrEndpoint {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new_for_test(
        execution_node: &str,
        config_key: &str,
        socket_path: &Path,
        herdr_session: &str,
    ) -> Result<Self, HostError> {
        Self::new(execution_node, config_key, socket_path, herdr_session)
    }

    pub(crate) fn new(
        execution_node: &str,
        config_key: &str,
        socket_path: &Path,
        herdr_session: &str,
    ) -> Result<Self, HostError> {
        let blank = |value: &str| value.trim().is_empty();
        if blank(execution_node)
            || blank(config_key)
            || blank(herdr_session)
            || !socket_path.is_absolute()
        {
            return Err(endpoint_missing());
        }
        Ok(Self {
            execution_node: execution_node.to_string(),
            config_key: config_key.to_string(),
            socket_path: socket_path.to_path_buf(),
            herdr_session: herdr_session.to_string(),
            herdr_home: None,
            mode: EndpointMode::LegacyDedicated,
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_herdr_home_for_test(self, herdr_home: &Path) -> Result<Self, HostError> {
        self.with_herdr_home(herdr_home)
    }

    /// The bootstrap home whose `config.toml` and `xdg/` the server must have been started with.
    pub(crate) fn with_herdr_home(self, herdr_home: &Path) -> Result<Self, HostError> {
        if !herdr_home.is_absolute() {
            return Err(endpoint_missing());
        }
        Ok(Self {
            herdr_home: Some(herdr_home.to_path_buf()),
            ..self
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_mode_for_test(self, mode: EndpointMode) -> Self {
        self.with_mode(mode)
    }

    pub(crate) fn with_mode(self, mode: EndpointMode) -> Self {
        Self { mode, ..self }
    }

    pub(crate) fn mode(&self) -> EndpointMode {
        self.mode
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn execution_node_for_test(&self) -> &str {
        self.execution_node()
    }

    pub(crate) fn execution_node(&self) -> &str {
        &self.execution_node
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn config_key_for_test(&self) -> &str {
        self.config_key()
    }

    pub(crate) fn config_key(&self) -> &str {
        &self.config_key
    }

    pub(crate) fn herdr_home(&self) -> Option<&Path> {
        self.herdr_home.as_deref()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn socket_path_for_test(&self) -> &Path {
        self.socket_path()
    }

    pub(crate) fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn herdr_session_for_test(&self) -> &str {
        self.herdr_session()
    }

    pub(crate) fn herdr_session(&self) -> &str {
        &self.herdr_session
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ControlPlane {
    Reachable,
    Unreachable,
    Incompatible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaneState {
    Present,
    Missing,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExecutionState {
    Live,
    Dead,
    Unknown,
}

/// Independent control-plane / pane / execution axes. Herdr has no server epoch:
/// `revision` and `shell_pid` are raw evidence for the identity owner, not a verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HerdrObservation {
    pub control_plane: ControlPlane,
    pub pane: PaneState,
    pub execution: ExecutionState,
    pub revision: Option<u64>,
    pub shell_pid: Option<u32>,
}

impl HerdrObservation {
    pub(crate) fn failed(control_plane: ControlPlane) -> Self {
        Self {
            control_plane,
            pane: PaneState::Unknown,
            execution: ExecutionState::Unknown,
            revision: None,
            shell_pid: None,
        }
    }

    pub(crate) fn presence(&self) -> HostPresence {
        if self.control_plane != ControlPlane::Reachable {
            return HostPresence::ProbeFailed;
        }
        match self.pane {
            PaneState::Present => HostPresence::Present,
            PaneState::Missing => HostPresence::Missing,
            PaneState::Unknown => HostPresence::ProbeFailed,
        }
    }

    pub(crate) fn liveness(&self) -> HostLiveness {
        if self.control_plane != ControlPlane::Reachable {
            return HostLiveness::ProbeError;
        }
        match (self.pane, self.execution) {
            (PaneState::Missing, _) => HostLiveness::DeadOrAbsent,
            (PaneState::Present, ExecutionState::Live) => HostLiveness::Live,
            (PaneState::Present, ExecutionState::Dead) => HostLiveness::DeadOrAbsent,
            _ => HostLiveness::ProbeError,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HerdrReadSource {
    Visible,
    Recent,
    RecentUnwrapped,
    Detection,
}

/// A `pane.read` rendering other than Herdr's default `text`; only `Ansi` keeps SGR styling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HerdrReadFormat {
    Ansi,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "method", content = "params")]
pub enum HerdrRequest {
    #[serde(rename = "ping")]
    Ping {},
    #[serde(rename = "session.snapshot")]
    SessionSnapshot {},
    #[serde(rename = "pane.get")]
    PaneGet { pane_id: String },
    #[serde(rename = "pane.process_info")]
    PaneProcessInfo { pane_id: String },
    #[serde(rename = "pane.read")]
    PaneRead {
        pane_id: String,
        source: HerdrReadSource,
        #[serde(skip_serializing_if = "Option::is_none")]
        lines: Option<u32>,
        strip_ansi: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        format: Option<HerdrReadFormat>,
    },
    #[serde(rename = "pane.close")]
    PaneClose { pane_id: String },
    #[serde(rename = "workspace.close")]
    WorkspaceClose {
        workspace_id: String,
        close_group: bool,
    },
    #[serde(rename = "pane.send_text")]
    PaneSendText { pane_id: String, text: String },
    #[serde(rename = "pane.send_keys")]
    PaneSendKeys { pane_id: String, keys: Vec<String> },
    /// Text then keys as one input; an invalid key makes the server write neither.
    #[serde(rename = "pane.send_input")]
    PaneSendInput {
        pane_id: String,
        text: String,
        keys: Vec<String>,
    },
    /// No command field: the command follows as input on its own connection, sent only to
    /// the same verified server.
    #[serde(rename = "workspace.create")]
    WorkspaceCreate {
        cwd: String,
        label: String,
        focus: bool,
    },
    #[serde(rename = "tab.create")]
    TabCreate {
        workspace_id: String,
        cwd: String,
        label: String,
        focus: bool,
    },
    #[serde(rename = "workspace.report_metadata")]
    WorkspaceReportMetadata {
        workspace_id: String,
        source: String,
        tokens: BTreeMap<String, String>,
    },
    #[serde(rename = "workspace.rename")]
    WorkspaceRename { workspace_id: String, label: String },
}

impl HerdrRequest {
    #[cfg(any(test, feature = "test-support"))]
    pub fn is_read_only_for_test(&self) -> bool {
        self.is_read_only()
    }

    /// Only these may be resent: a retry cannot deliver input twice. Anything not
    /// listed, including a request added later, counts as a mutation.
    pub(crate) fn is_read_only(&self) -> bool {
        matches!(
            self,
            Self::Ping {}
                | Self::SessionSnapshot {}
                | Self::PaneGet { .. }
                | Self::PaneProcessInfo { .. }
                | Self::PaneRead { .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HerdrCall {
    pub id: String,
    #[serde(flatten)]
    pub request: HerdrRequest,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct HerdrPane {
    pub pane_id: String,
    pub workspace_id: String,
    pub tab_id: String,
    pub revision: u64,
    pub cwd: Option<String>,
    pub foreground_cwd: Option<String>,
    pub agent_status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct HerdrSnapshot {
    pub version: String,
    pub protocol: u32,
    pub panes: Vec<HerdrPane>,
    /// Absent in a reply that omits it; a reader that needs labels treats that as incomplete.
    #[serde(default)]
    pub workspaces: Option<Vec<HerdrWorkspace>>,
    #[serde(default)]
    pub tabs: Option<Vec<HerdrTab>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct HerdrTab {
    pub workspace_id: String,
    pub tab_id: String,
    pub label: String,
    pub pane_count: u32,
}

#[cfg(unix)]
impl HerdrSnapshot {
    pub(crate) fn checked_tabs(&self) -> Result<&[HerdrTab], String> {
        use std::collections::{HashMap, HashSet};
        let invalid = "incomplete Herdr tab snapshot";
        let tabs = self.tabs.as_deref().ok_or(invalid)?;
        let mut ids = HashSet::new();
        let mut panes = HashMap::new();
        for pane in &self.panes {
            if pane.pane_id.trim().is_empty() || !ids.insert(&pane.pane_id) {
                return Err(invalid.into());
            }
            *panes
                .entry((&pane.workspace_id, &pane.tab_id))
                .or_insert(0usize) += 1;
        }
        let mut counts = HashMap::new();
        for tab in tabs {
            if tab.tab_id.trim().is_empty()
                || panes.remove(&(&tab.workspace_id, &tab.tab_id)) != Some(tab.pane_count as usize)
            {
                return Err(invalid.into());
            }
            let count = counts.entry(&tab.workspace_id).or_insert((0usize, 0usize));
            count.0 += 1;
            count.1 += tab.pane_count as usize;
        }
        for workspace in self.workspaces.as_deref().ok_or(invalid)? {
            if workspace.workspace_id.trim().is_empty()
                || counts.remove(&workspace.workspace_id)
                    != Some((workspace.tab_count as usize, workspace.pane_count as usize))
            {
                return Err(invalid.into());
            }
        }
        if !panes.is_empty() || !counts.is_empty() {
            return Err(invalid.into());
        }
        Ok(tabs)
    }

    pub(crate) fn exact_tab(&self, marker: &str) -> Result<Option<&HerdrPane>, String> {
        let mut matching = self
            .checked_tabs()?
            .iter()
            .filter(|tab| tab.label == marker);
        let Some(tab) = matching.next() else {
            return Ok(None);
        };
        if tab.pane_count != 1 || matching.next().is_some() {
            return Err("ambiguous Herdr tab marker".into());
        }
        Ok(self
            .panes
            .iter()
            .find(|pane| pane.workspace_id == tab.workspace_id && pane.tab_id == tab.tab_id))
    }

    pub(crate) fn child_close_safe(&self, pane: &str, marker: &str, parent: &str) -> bool {
        let Ok(Some(child)) = self.exact_tab(marker) else {
            return false;
        };
        child.pane_id == pane
            && pane != parent
            && self.panes.iter().any(|p| {
                p.pane_id == parent
                    && p.workspace_id == child.workspace_id
                    && p.tab_id != child.tab_id
            })
            && self.workspaces.as_ref().is_some_and(|workspaces| {
                workspaces.iter().any(|workspace| {
                    workspace.workspace_id == child.workspace_id && workspace.tab_count >= 2
                })
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct HerdrWorkspace {
    pub workspace_id: String,
    pub label: String,
    pub pane_count: u32,
    pub tab_count: u32,
    #[serde(default)]
    pub tokens: serde_json::Value,
}

impl HerdrWorkspace {
    pub(crate) fn launch_token(&self) -> Option<&str> {
        self.tokens.get(LAUNCH_TOKEN)?.as_str()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct HerdrProcessInfo {
    pub pane_id: String,
    pub shell_pid: Option<u32>,
    pub tty: Option<String>,
    pub foreground_process_group_id: Option<u32>,
    /// `None` when the server sent no list, which is not the same as an empty one.
    #[serde(default)]
    pub foreground_processes: Option<Vec<HerdrForegroundProcess>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct HerdrForegroundProcess {
    pub pid: u32,
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct HerdrRead {
    pub pane_id: String,
    pub source: HerdrReadSource,
    pub text: String,
    pub revision: u64,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HerdrResult {
    Pong {
        version: String,
        protocol: u32,
    },
    SessionSnapshot {
        snapshot: HerdrSnapshot,
    },
    PaneInfo {
        pane: HerdrPane,
    },
    PaneProcessInfo {
        process_info: HerdrProcessInfo,
    },
    PaneRead {
        read: HerdrRead,
    },
    WorkspaceCreated {
        root_pane: HerdrPane,
    },
    TabCreated {
        tab: HerdrTab,
        root_pane: HerdrPane,
    },
    WorkspaceInfo {
        workspace: HerdrWorkspace,
    },
    Ok,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct HerdrErrorBody {
    pub code: String,
    pub message: String,
}

#[derive(Deserialize)]
struct RawReply {
    id: String,
    result: Option<HerdrResult>,
    error: Option<HerdrErrorBody>,
}

/// One correlated reply: exactly one of `result` / `error`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RawReply")]
pub struct HerdrReply {
    pub id: String,
    pub body: Result<HerdrResult, HerdrErrorBody>,
}

impl TryFrom<RawReply> for HerdrReply {
    type Error = String;

    fn try_from(raw: RawReply) -> Result<Self, Self::Error> {
        let body = match (raw.result, raw.error) {
            (Some(result), None) => Ok(result),
            (None, Some(error)) => Err(error),
            _ => {
                return Err(format!(
                    "reply {} needs exactly one of result/error",
                    raw.id
                ));
            }
        };
        Ok(Self { id: raw.id, body })
    }
}
