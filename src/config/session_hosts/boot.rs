use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::domain::host_observation::HostKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointMode {
    UserDefault,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionHostsConfig {
    #[serde(default, skip_serializing, deserialize_with = "super::ignore_retired")]
    pub herdr: HerdrSection,
    #[serde(default, skip_serializing, deserialize_with = "super::ignore_retired")]
    pub default_endpoint: (),
    #[serde(default, skip_serializing_if = "crate::config::is_default")]
    pub herdr_core: CoreSection,
    #[serde(default, skip_serializing_if = "crate::config::is_default")]
    pub rex: CoreSection,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tmux_channels: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HerdrSection {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub endpoints: BTreeMap<String, EndpointConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub channels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CoreSection {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub endpoints: BTreeMap<String, CoreConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub channels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CoreConfig {
    pub execution_node: String,
    pub socket_path: PathBuf,
}

impl SessionHostsConfig {
    pub(super) fn cores(&self) -> [(HostKind, &CoreSection); 2] {
        [
            (HostKind::HerdrCore, &self.herdr_core),
            (HostKind::Rex, &self.rex),
        ]
    }

    pub(super) fn core_mut(&mut self, kind: HostKind) -> Option<&mut CoreSection> {
        [
            (HostKind::HerdrCore, &mut self.herdr_core),
            (HostKind::Rex, &mut self.rex),
        ]
        .into_iter()
        .find_map(|(host, section)| (host == kind).then_some(section))
    }

    pub(super) fn core_endpoints(&self) -> impl Iterator<Item = ChannelEndpoint> {
        self.cores().into_iter().flat_map(|(host, section)| {
            let endpoints = section.endpoints.iter();
            endpoints.map(move |(key, core)| ChannelEndpoint {
                host,
                key: key.clone(),
                execution_node: core.execution_node.trim().to_owned(),
                socket_path: core.socket_path.clone(),
                herdr_home: PathBuf::new(),
                herdr_session: String::new(),
            })
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EndpointConfig {
    pub mode: EndpointMode,
    pub execution_node: String,
    #[serde(default)]
    pub socket_path: PathBuf,
    #[serde(default)]
    pub herdr_home: PathBuf,
    #[serde(default)]
    pub herdr_session: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelEndpoint {
    pub host: HostKind,
    pub key: String,
    pub execution_node: String,
    pub socket_path: PathBuf,
    pub herdr_home: PathBuf,
    pub herdr_session: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BootSessionHosts {
    pub(super) config: SessionHostsConfig,
    pub(super) channels: BTreeMap<u64, ChannelEndpoint>,
    pub(super) cores: BTreeMap<u64, ChannelEndpoint>,
    pub(super) local_node: Option<String>,
}

impl BootSessionHosts {
    pub fn core_endpoint(&self, channel: u64) -> Option<&ChannelEndpoint> {
        self.cores.get(&channel)
    }

    pub fn herdr_endpoint(&self, channel: u64) -> Option<&ChannelEndpoint> {
        self.channels.get(&channel)
    }

    pub fn local_node(&self) -> Option<&str> {
        self.local_node.as_deref()
    }

    pub fn local_cores(&self) -> Vec<ChannelEndpoint> {
        let Some(node) = self.local_node() else {
            return Vec::new();
        };
        let cores = self.config.core_endpoints();
        cores.filter(|core| core.execution_node == node).collect()
    }

    pub fn channels(&self) -> &BTreeMap<u64, ChannelEndpoint> {
        &self.channels
    }

    pub fn channel_endpoints(&self) -> BTreeMap<u64, &str> {
        self.cores
            .iter()
            .map(|(id, endpoint)| (*id, endpoint.key.as_str()))
            .collect()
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
        let endpoint = boot.herdr_endpoint(channel).or_else(|| {
            (logical_channel != channel)
                .then(|| boot.herdr_endpoint(logical_channel))
                .flatten()
        })?;
        (boot.local_node() == Some(endpoint.execution_node.as_str())).then(|| endpoint.clone())
    })
}

pub fn has_herdr_endpoint(channel: u64) -> bool {
    with_boot(|boot| boot.is_some_and(|boot| boot.herdr_endpoint(channel).is_some()))
}

pub fn core_endpoint(channel: u64) -> Option<ChannelEndpoint> {
    with_boot(|boot| boot.and_then(|boot| boot.core_endpoint(channel)).cloned())
}

pub fn local_cores() -> Vec<ChannelEndpoint> {
    with_boot(|boot| boot.map_or_else(Vec::new, BootSessionHosts::local_cores))
}

pub(crate) fn configured_channel_ids() -> Vec<String> {
    let ids = |boot: &BootSessionHosts| {
        let ids = boot.channels.keys().chain(boot.cores.keys());
        ids.map(u64::to_string).collect()
    };
    with_boot(|boot| boot.map_or_else(Vec::new, ids))
}

pub fn local_node() -> Option<String> {
    with_boot(|boot| {
        boot.and_then(BootSessionHosts::local_node)
            .map(str::to_owned)
    })
}
