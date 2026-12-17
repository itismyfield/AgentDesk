use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointMode {
    #[default]
    LegacyDedicated,
    UserDefault,
}

impl EndpointMode {
    fn is_legacy(&self) -> bool {
        *self == Self::LegacyDedicated
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionHostsConfig {
    #[serde(default, skip_serializing_if = "HerdrSection::is_empty")]
    pub herdr: HerdrSection,
    /// Discord channels that keep tmux when a Herdr default is configured.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tmux_channels: Vec<String>,
}

impl SessionHostsConfig {
    pub fn is_empty(&self) -> bool {
        self.herdr.is_empty() && self.tmux_channels.is_empty()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HerdrSection {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub endpoints: BTreeMap<String, EndpointConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_endpoint: Option<String>,
    /// Discord channel id to endpoint key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub channels: BTreeMap<String, String>,
    /// Idle cleanup threshold in minutes for workspaces and sessions. Defaults to 360.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_workspace_minutes: Option<u64>,
}

impl HerdrSection {
    pub fn is_empty(&self) -> bool {
        self.endpoints.is_empty()
            && self.default_endpoint.is_none()
            && self.channels.is_empty()
            && self.idle_workspace_minutes.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EndpointConfig {
    #[serde(default, skip_serializing_if = "EndpointMode::is_legacy")]
    pub mode: EndpointMode,
    /// The `cluster.instance_id` of the only node that may run this endpoint.
    pub execution_node: String,
    #[serde(default)]
    pub socket_path: PathBuf,
    #[serde(default)]
    pub herdr_home: PathBuf,
    #[serde(default)]
    pub herdr_session: String,
}

/// One configured endpoint, named by its config key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelEndpoint {
    pub key: String,
    pub execution_node: String,
    pub socket_path: PathBuf,
    pub herdr_home: PathBuf,
    pub herdr_session: String,
}

/// The validated section and this node's id, as the process booted with them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BootSessionHosts {
    pub(super) config: SessionHostsConfig,
    pub(super) channels: BTreeMap<u64, ChannelEndpoint>,
    pub(super) local_node: Option<String>,
}

impl BootSessionHosts {
    pub fn herdr_endpoint(&self, channel: u64) -> Option<&ChannelEndpoint> {
        self.channels.get(&channel)
    }

    pub fn local_node(&self) -> Option<&str> {
        self.local_node.as_deref()
    }

    pub fn channels(&self) -> &BTreeMap<u64, ChannelEndpoint> {
        &self.channels
    }

    pub fn config(&self) -> &SessionHostsConfig {
        &self.config
    }
}

pub(super) static BOOT: OnceLock<BootSessionHosts> = OnceLock::new();

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub(super) static FORCED: std::cell::RefCell<Option<BootSessionHosts>> = const { std::cell::RefCell::new(None) };
}

/// The boot section, or `None` before install, which configures nothing.
pub fn with_boot<R>(read: impl FnOnce(Option<&BootSessionHosts>) -> R) -> R {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(forced) = FORCED.with(|forced| forced.borrow().clone()) {
        return read(Some(&forced));
    }
    read(BOOT.get())
}

pub fn herdr_endpoint(channel: u64) -> Option<ChannelEndpoint> {
    with_boot(|boot| boot.and_then(|boot| boot.herdr_endpoint(channel)).cloned())
}

#[cfg(unix)]
pub(crate) fn recorded_channel_endpoint(
    channel: u64,
    logical_channel: u64,
) -> Option<ChannelEndpoint> {
    with_boot(|boot| {
        let boot = boot?;
        if boot
            .config()
            .tmux_channels
            .iter()
            .any(|id| id.parse() == Ok(channel))
        {
            return None;
        }
        let endpoint = boot.herdr_endpoint(channel).or_else(|| {
            (logical_channel != channel)
                .then(|| boot.herdr_endpoint(logical_channel))
                .flatten()
        })?;
        (boot.local_node() == Some(endpoint.execution_node.as_str())).then(|| endpoint.clone())
    })
}

/// Whether boot config routes this channel to a Herdr endpoint; callers outside the host-policy owners ask this instead of reading the endpoint.
pub fn has_herdr_endpoint(channel: u64) -> bool {
    with_boot(|boot| boot.is_some_and(|boot| boot.herdr_endpoint(channel).is_some()))
}

/// Every Herdr-configured channel id as text, for SQL that must leave their rows alone.
pub(crate) fn configured_channel_ids() -> Vec<String> {
    let ids = |boot: &BootSessionHosts| boot.channels().keys().map(u64::to_string).collect();
    with_boot(|boot| boot.map_or_else(Vec::new, ids))
}

pub fn local_node() -> Option<String> {
    with_boot(|boot| {
        boot.and_then(BootSessionHosts::local_node)
            .map(str::to_owned)
    })
}
