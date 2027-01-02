use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, PoisonError, RwLock};

use serde::{Deserialize, Serialize};

use crate::config::runtime_settings::{HostingRequest, HostingRequests};
use crate::domain::host_observation::HostKind;

macro_rules! define_session_hosts_config {
    ($(($kind:ident, $storage:ident, $($rest:tt)*)),+ $(,)?) => {
        #[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
        #[serde(deny_unknown_fields)]
        pub struct SessionHostsConfig {
            #[serde(
                rename = "herdr",
                default,
                skip_serializing,
                deserialize_with = "crate::config::ignore_retired"
            )]
            pub retired: (),
            #[serde(
                default,
                skip_serializing,
                deserialize_with = "crate::config::ignore_retired"
            )]
            pub default_endpoint: (),
            $(
                #[serde(default, skip_serializing_if = "crate::config::is_default")]
                pub $storage: CoreSection,
            )+
            #[serde(default, skip_serializing_if = "Vec::is_empty")]
            pub tmux_channels: Vec<String>,
        }

        impl SessionHostsConfig {
            pub(super) fn cores(&self) -> [(HostKind, &CoreSection); [$(stringify!($kind)),+].len()] {
                [$((HostKind::$kind, &self.$storage)),+]
            }

            pub(super) fn core_mut(&mut self, kind: HostKind) -> Option<&mut CoreSection> {
                [$((HostKind::$kind, &mut self.$storage)),+]
                    .into_iter()
                    .find_map(|(host, section)| (host == kind).then_some(section))
            }
        }
    };
}

adk_base::session_host_engines!(define_session_hosts_config);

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
    pub(super) fn core_endpoints(&self) -> impl Iterator<Item = ChannelEndpoint> {
        self.cores().into_iter().flat_map(|(host, section)| {
            let endpoints = section.endpoints.iter();
            endpoints.map(move |(key, core)| ChannelEndpoint {
                host,
                key: key.clone(),
                execution_node: core.execution_node.trim().to_owned(),
                socket_path: core.socket_path.clone(),
                session_name: String::new(),
            })
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelEndpoint {
    pub host: HostKind,
    pub key: String,
    pub execution_node: String,
    pub socket_path: PathBuf,
    pub session_name: String,
}

impl ChannelEndpoint {
    pub fn location_fields(&self) -> (&str, &str, &str, &Path) {
        (
            self.host.as_str(),
            &self.execution_node,
            &self.key,
            &self.socket_path,
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BootSessionHosts {
    pub(super) config: SessionHostsConfig,
    pub(super) cores: BTreeMap<u64, ChannelEndpoint>,
    pub(super) held: BTreeMap<u64, String>,
    pub(super) local_node: Option<String>,
}

impl BootSessionHosts {
    pub fn core_endpoint(&self, channel: u64) -> Option<&ChannelEndpoint> {
        self.cores
            .get(&channel)
            .filter(|_| !self.held.contains_key(&channel))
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

#[derive(Default)]
pub(crate) struct Hosting {
    pub(crate) requests: HostingRequests,
    pub(super) hosts: Option<Arc<BootSessionHosts>>,
}

pub(crate) static HOSTING: LazyLock<RwLock<Hosting>> = LazyLock::new(Default::default);

pub(crate) fn hosting_request(
    provider: Option<&str>,
    channel: Option<u64>,
) -> Option<HostingRequest> {
    let hosting = HOSTING.read().unwrap_or_else(PoisonError::into_inner);
    let requests = &hosting.requests;
    match provider {
        Some(id) => requests
            .get(id)
            .and_then(|map| map.get(&channel).or_else(|| map.get(&None))),
        None => requests.values().find_map(|map| map.get(&channel)),
    }
    .copied()
}

pub(crate) fn bound_to_another(provider: &str, channel: u64) -> bool {
    let hosting = HOSTING.read().unwrap_or_else(PoisonError::into_inner);
    let bound = |id: &String| hosting.requests[id].contains_key(&Some(channel));
    let mut owners = hosting.requests.keys().filter(|id| bound(id)).peekable();
    owners.peek().is_some() && owners.all(|id| id != provider)
}

pub(crate) fn screen_bindings() -> BTreeMap<u64, Vec<String>> {
    let hosting = HOSTING.read().unwrap_or_else(PoisonError::into_inner);
    let mut channels = BTreeMap::new();
    for (provider, requests) in &hosting.requests {
        for (&id, request) in requests {
            if let Some(id) = id
                && request.enabled
            {
                channels
                    .entry(id)
                    .or_insert_with(Vec::new)
                    .push(provider.clone());
            }
        }
    }
    channels
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub(super) static FORCED: std::cell::RefCell<Option<BootSessionHosts>> = const { std::cell::RefCell::new(None) };
}

pub fn with_boot<R>(read: impl FnOnce(Option<&BootSessionHosts>) -> R) -> R {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(forced) = FORCED.with(|forced| forced.borrow().clone()) {
        return read(Some(&forced));
    }
    let snapshot = HOSTING
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .hosts
        .clone();
    read(snapshot.as_deref())
}

pub(crate) fn assignment_held(channel: u64) -> bool {
    with_boot(|boot| boot.is_some_and(|boot| boot.held.contains_key(&channel)))
}

pub fn core_endpoint(channel: u64) -> Option<ChannelEndpoint> {
    with_boot(|boot| boot?.core_endpoint(channel).cloned())
}

pub(crate) fn core_on(channel: u64, node: &str) -> Option<ChannelEndpoint> {
    core_endpoint(channel)?.on_node(node)
}

pub(crate) fn has_core_assignment(channel: u64, parent: Option<u64>) -> bool {
    with_boot(|boot| {
        let assigned = |id| boot.is_some_and(|boot| boot.core_endpoint(id).is_some());
        assigned(channel) || parent.is_some_and(assigned)
    })
}

pub fn local_cores() -> Vec<ChannelEndpoint> {
    with_boot(|boot| boot.map_or_else(Vec::new, BootSessionHosts::local_cores))
}

pub(crate) fn configured_channel_ids() -> Vec<String> {
    let ids = |boot: &BootSessionHosts| {
        let ids = boot.cores.keys();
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
