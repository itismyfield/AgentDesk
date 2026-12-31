use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::path::PathBuf;

use anyhow::{Result, ensure};

use super::{Config, channel_effective_tui_request, tui_binding_ids};
use crate::domain::host_observation::HostKind;

macro_rules! define_default_key {
    (($kind:ident, $first:ident, $($first_rest:tt)*) $(, ($next:ident, $storage:ident, $($rest:tt)*))* $(,)?) => {
        const DEFAULT_KEY: &str = concat!(
            "session_hosts.", stringify!($first), ".default_endpoint"
            $(, " or session_hosts.", stringify!($storage), ".default_endpoint")*
        );
    };
}

adk_base::session_host_engines!(define_default_key);
const TMUX_KEY: &str = "session_hosts.tmux_channels";

pub(crate) mod boot;

#[cfg(any(test, feature = "test-support"))]
use boot::FORCED;
use boot::HOSTING;
pub(crate) use boot::configured_channel_ids;

pub use boot::{
    BootSessionHosts, ChannelEndpoint, CoreConfig, CoreSection, SessionHostsConfig, core_endpoint,
    local_cores, local_node, with_boot,
};

impl BootSessionHosts {
    pub fn from_config(config: &Config) -> Result<Self> {
        test_instance_validation::validate_session_hosts(config).map_err(anyhow::Error::msg)?;
        let assigned = validate_effective(config)?;
        for error in assigned.held.values() {
            tracing::warn!(%error);
        }
        Ok(Self {
            config: placed_hosts(config).into_owned(),
            cores: assigned.cores,
            held: assigned.held,
            local_node: config.cluster.node_name(),
        })
    }

    pub fn restart_required(&self, config: &Config) -> bool {
        self.config != *placed_hosts(config)
            || self.local_node != config.cluster.node_name()
            || validate_effective(config).map_or(true, |assigned| {
                assigned.held != self.held || assigned.cores != self.cores
            })
    }
}

fn configured_node(config: &Config) -> Option<&str> {
    config
        .cluster
        .instance_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
}

fn placed_hosts(config: &Config) -> std::borrow::Cow<'_, SessionHostsConfig> {
    let mut hosts = std::borrow::Cow::Borrowed(&config.session_hosts);
    if config.cluster.enabled
        && configured_node(config) == Some(super::ClusterConfig::STANDALONE_NODE)
        && let Some(node) = config.cluster.node_name()
    {
        for (kind, _) in config.session_hosts.cores() {
            let endpoints = hosts.to_mut().core_mut(kind).into_iter();
            for core in endpoints.flat_map(|section| section.endpoints.values_mut()) {
                if core.execution_node.trim() == super::ClusterConfig::STANDALONE_NODE {
                    core.execution_node.clone_from(&node);
                }
            }
        }
    }
    hosts
}

pub(crate) fn validate(config: &Config) -> Result<()> {
    test_instance_validation::validate_session_hosts(config).map_err(anyhow::Error::msg)?;
    validate_effective(config).map(drop)
}

pub fn configure_onboarding_core(
    config: &mut Config,
    choice: Option<&str>,
    probe: impl FnOnce(HostKind, &[ChannelEndpoint]) -> Option<PathBuf>,
) -> Result<(), String> {
    let Some(choice) = choice else {
        if cfg!(windows) && !config.cluster.enabled && configured_node(config).is_none() {
            config.cluster.instance_id = Some("single-node".into());
        }
        return Ok(());
    };
    let kind = HostKind::from_label(choice).ok_or("unknown terminal engine")?;
    let assigned = configured_assignments(&config.session_hosts).map_err(|e| e.to_string())?;
    let cores = BootSessionHosts::from_config(config)
        .map_err(|e| e.to_string())?
        .local_cores();
    let socket_path = probe(kind, &cores).ok_or_else(|| {
        format!(
            "{} is unavailable. Run agentdesk doctor and select a working engine.",
            kind.label()
        )
    })?;
    if assigned
        .default
        .as_ref()
        .is_some_and(|default| default.host == kind && default.socket_path == socket_path)
    {
        return Ok(());
    }
    if let Some(old) = assigned.default.as_ref() {
        let kept = assigned.unassigned_tui_channels(config).into_iter();
        let kept = kept.map(|id| (id.to_string(), old.key.clone()));
        let core = config
            .session_hosts
            .core_mut(old.host)
            .ok_or("invalid previous host")?;
        core.channels.extend(kept);
        core.default_endpoint = None;
    }
    let env = std::env::var("AGENTDESK_INSTANCE_ID").ok();
    let node = [config.cluster.instance_id.as_deref(), env.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|id| !id.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let core = config
        .session_hosts
        .core_mut(kind)
        .ok_or("invalid terminal engine")?;
    let key = core
        .endpoints
        .iter()
        .find_map(|(key, endpoint)| (endpoint.execution_node.trim() == node).then(|| key.clone()))
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    core.endpoints.entry(key.clone()).or_insert(CoreConfig {
        execution_node: node.clone(),
        socket_path,
    });
    core.default_endpoint = Some(key);
    config.cluster.instance_id = Some(node);
    Ok(())
}

pub fn onboarding_default(config: &Config) -> Option<&'static str> {
    let assigned = configured_assignments(&config.session_hosts).ok()?;
    Some(assigned.default?.host.label())
}

fn validate_effective(config: &Config) -> Result<HostAssignments> {
    let mut assignments = configured_assignments(&placed_hosts(config))?;
    if let Some(default) = assignments.default.clone() {
        for channel in assignments.unassigned_tui_channels(config) {
            assignments.cores.insert(channel, default.clone());
        }
    }
    for (&channel, core) in &assignments.cores {
        let key = format!("session_hosts.{}.channels", core.host.as_str());
        if let Err(error) = bound_as_tui(config, &key, channel) {
            assignments.held.insert(channel, error.to_string());
        }
    }
    let held = &assignments.held;
    assignments.cores.retain(|id, _| !held.contains_key(id));
    Ok(assignments)
}

pub fn audit_tui_hosts(config: &Config) -> Result<()> {
    let assignments = validate_effective(config)?;
    if let Some(error) = assignments.held.values().next() {
        anyhow::bail!("{error}");
    }
    if !cfg!(windows) && assignments.default.is_none() {
        let unassigned = assignments.unassigned_tui_channels(config);
        ensure!(
            unassigned.is_empty(),
            "{DEFAULT_KEY} is required for unassigned Claude or Codex TUI channels: {unassigned:?}"
        );
    }
    Ok(())
}

#[derive(Default)]
struct HostAssignments {
    cores: BTreeMap<u64, ChannelEndpoint>,
    default: Option<ChannelEndpoint>,
    held: BTreeMap<u64, String>,
}

impl HostAssignments {
    fn unassigned_tui_channels(&self, config: &Config) -> BTreeSet<u64> {
        tui_binding_ids(config, config.agy_acp.enabled && self.default.is_some())
            .flatten()
            .filter(|id| !self.cores.contains_key(id) && !self.held.contains_key(id))
            .collect()
    }
}

fn parse_channel_id(raw: &str, key: &str) -> Result<u64> {
    raw.trim()
        .parse::<NonZeroU64>()
        .map(NonZeroU64::get)
        .map_err(|_| anyhow::anyhow!("{key}: {raw:?} is not a channel id"))
}

impl ChannelEndpoint {
    pub fn on_node(&self, node: &str) -> Option<Self> {
        let base = self;
        if node == base.execution_node {
            return Some(base.clone());
        }
        with_boot(|boot| {
            let hosts = boot?.config();
            let mut options = hosts
                .core_endpoints()
                .filter(|e| e.host == base.host && e.execution_node == node);
            let only = options.next()?;
            options.next().is_none().then_some(only)
        })
    }
}
fn configured_assignments(hosts: &SessionHostsConfig) -> Result<HostAssignments> {
    let mut assigned = HostAssignments::default();
    ensure!(
        hosts.tmux_channels.is_empty(),
        "{TMUX_KEY}: tmux session hosting has been retired"
    );
    let mut nodes = BTreeSet::new();
    let configured: Vec<_> = hosts.core_endpoints().collect();
    for core in &configured {
        let at = format!(
            "session_hosts.{}.endpoints.{}",
            core.host.as_str(),
            core.key
        );
        ensure!(!core.key.trim().is_empty(), "{at}: empty key");
        ensure!(
            !core.execution_node.is_empty(),
            "{at}.execution_node is empty"
        );
        ensure!(
            core.socket_path.is_absolute(),
            "{at}.socket_path is not absolute"
        );
        ensure!(
            nodes.insert((core.host.as_str(), &core.execution_node)),
            "{at}: node {} already has one",
            core.execution_node
        );
    }
    for (host, section) in hosts.cores() {
        let at = format!("session_hosts.{}", host.as_str());
        let named = |key: &str, at: &str| {
            let core = configured
                .iter()
                .find(|it| it.host == host && it.key == key);
            core.cloned()
                .ok_or_else(|| anyhow::anyhow!("{at} names unknown endpoint {key:?}"))
        };
        if let Some(key) = &section.default_endpoint {
            let at = format!("{at}.default_endpoint");
            ensure!(
                assigned.default.is_none(),
                "{at}: another host is the default already"
            );
            assigned.default = Some(named(key, &at)?);
        }
        for (raw, key) in &section.channels {
            let at = format!("{at}.channels");
            let channel = parse_channel_id(raw, &at)?;
            let endpoint = named(key, &at)?;
            let cores = &mut assigned.cores;
            if assigned.held.contains_key(&channel) || cores.insert(channel, endpoint).is_some() {
                assigned
                    .held
                    .insert(channel, format!("{at}: channel {channel} is listed twice"));
                cores.remove(&channel);
            }
        }
    }
    Ok(assigned)
}

fn bound_as_tui(config: &Config, key: &str, channel: u64) -> Result<()> {
    let bindings = config.agents.iter().flat_map(|agent| agent.channels.iter());
    let mut found = false;
    for (provider_key, binding) in bindings {
        if binding.channel_id().and_then(|id| id.parse::<u64>().ok()) != Some(channel) {
            continue;
        }
        found = true;
        let provider = binding
            .provider()
            .unwrap_or_else(|| provider_key.to_owned());
        let provider = provider.trim().to_ascii_lowercase();
        let tui = channel_effective_tui_request(config, binding, &provider);
        ensure!(
            matches!(provider.as_str(), "claude" | "codex") && tui
                || cfg!(unix) && provider == "antigravity",
            "{key}: channel {channel} cannot use this session host"
        );
    }
    ensure!(found, "{key}: channel {channel} is not registered");
    Ok(())
}

pub(crate) fn channel_bindings(
    config: &Config,
) -> impl Iterator<Item = (String, u64, &super::AgentChannelConfig)> {
    let bindings = config.agents.iter().flat_map(|agent| agent.channels.iter());
    bindings.filter_map(|(channel_kind, channel)| {
        let channel_id = channel.channel_id()?.parse::<u64>().ok()?;
        let provider_id = channel
            .provider()
            .unwrap_or_else(|| channel_kind.to_string());
        Some((provider_id.trim().to_ascii_lowercase(), channel_id, channel))
    })
}

pub(crate) fn hosting_requests(config: &Config) -> BTreeMap<String, BTreeMap<Option<u64>, bool>> {
    let mut requests = BTreeMap::<String, BTreeMap<Option<u64>, bool>>::new();
    for key in config.providers.keys() {
        let provider = key.trim().to_ascii_lowercase();
        let default = super::effective_tui_request(config, &provider, None, None);
        requests.entry(provider).or_default().insert(None, default);
    }
    let mut bindings = BTreeMap::new();
    for (provider, channel, binding) in channel_bindings(config) {
        let (runtime, hosting) = bindings.entry((provider, channel)).or_insert((None, None));
        *runtime = super::channel_runtime_mode_explicit(binding).or(*runtime);
        *hosting = binding.tui_hosting().or(*hosting);
    }
    for ((provider, channel), (runtime, hosting)) in bindings {
        let enabled = super::effective_tui_request(config, &provider, runtime, hosting);
        requests
            .entry(provider)
            .or_default()
            .insert(Some(channel), enabled);
    }
    requests
}

pub(crate) fn refresh_bindings(config: &Config) -> Result<()> {
    let hosts = HOSTING
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .hosts
        .clone();
    let next = if let Some(installed) = hosts {
        let mut updated = config.clone();
        updated.session_hosts = installed.config.clone();
        Some(std::sync::Arc::new(BootSessionHosts::from_config(
            &updated,
        )?))
    } else {
        None
    };
    let mut hosting = HOSTING
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    hosting.requests = hosting_requests(config);
    hosting.hosts = next;
    Ok(())
}

pub fn install(config: &Config) -> Result<()> {
    let hosts = BootSessionHosts::from_config(config)?;
    HOSTING
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .hosts
        .get_or_insert_with(|| std::sync::Arc::new(hosts));
    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
pub struct ForcedSessionHosts(Option<BootSessionHosts>);

#[cfg(any(test, feature = "test-support"))]
pub fn force_for_test(local_node: Option<&str>, channels: &[(u64, &str)]) -> ForcedSessionHosts {
    force_at_for_test(local_node, channels, "/adk/hosted/agentdesk.sock", None)
}

#[cfg(any(test, feature = "test-support"))]
pub fn force_at_for_test(
    local_node: Option<&str>,
    channels: &[(u64, &str)],
    socket: impl AsRef<std::path::Path>,
    key: Option<&str>,
) -> ForcedSessionHosts {
    let endpoint = |execution_node: &str| ChannelEndpoint {
        host: HostKind::HerdrCore,
        key: key.map_or_else(|| format!("{execution_node}-endpoint"), str::to_owned),
        execution_node: execution_node.to_owned(),
        socket_path: socket.as_ref().into(),
        session_name: "agentdesk".into(),
    };
    let channels: BTreeMap<u64, ChannelEndpoint> = channels
        .iter()
        .map(|(channel, node)| (*channel, endpoint(node)))
        .collect();
    let mut config = SessionHostsConfig::default();
    for (channel, endpoint) in &channels {
        let written = CoreConfig {
            execution_node: endpoint.execution_node.clone(),
            socket_path: endpoint.socket_path.clone(),
        };
        let hosted = &mut config.herdr_core;
        hosted.endpoints.insert(endpoint.key.clone(), written);
        hosted
            .channels
            .insert(channel.to_string(), endpoint.key.clone());
    }
    let boot = BootSessionHosts {
        config,
        cores: channels,
        held: BTreeMap::new(),
        local_node: local_node.map(str::to_owned),
    };
    ForcedSessionHosts(FORCED.with(|forced| forced.replace(Some(boot))))
}

#[cfg(any(test, feature = "test-support"))]
pub fn force_config_for_test(config: &Config) -> ForcedSessionHosts {
    let boot = BootSessionHosts::from_config(config).expect("valid session_hosts");
    ForcedSessionHosts(FORCED.with(|forced| forced.replace(Some(boot))))
}

#[cfg(any(test, feature = "test-support"))]
pub fn install_for_test(local_node: Option<&str>, channels: &[(u64, &str)]) {
    let forced = force_for_test(local_node, channels);
    let boot = FORCED
        .with(|forced| forced.borrow().clone())
        .expect("forced section");
    drop(forced);
    assert!(
        HOSTING
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .hosts
            .replace(std::sync::Arc::new(boot))
            .is_none(),
        "the boot section is installed once per process"
    );
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for ForcedSessionHosts {
    fn drop(&mut self) {
        FORCED.with(|forced| *forced.borrow_mut() = self.0.take());
    }
}

#[cfg(test)]
#[path = "session_hosts_tests.rs"]
mod tests;

pub(crate) mod test_instance_validation {
    use std::path::{Component, Path};

    use super::Config;

    pub(crate) fn validate_session_hosts(config: &Config) -> Result<(), String> {
        let Some(instance) = crate::config::test_instance::current()? else {
            return Ok(());
        };
        if config.cluster.instance_id.as_deref() != Some(&instance.instance_id) {
            return Err("test instance id differs from its receipt".into());
        }
        validate_cores(config, &instance.instance_id, &instance.root)
    }

    pub(crate) fn validate_cores(
        config: &Config,
        instance: &str,
        root: &Path,
    ) -> Result<(), String> {
        let leaves = |path: &Path| path.components().any(|part| part == Component::ParentDir);
        let mut cores = config.session_hosts.core_endpoints();
        if cores.any(|core| {
            core.execution_node != instance
                || !core.socket_path.starts_with(root)
                || leaves(&core.socket_path)
        }) {
            return Err("a test session core needs its own socket under the test root".into());
        }
        Ok(())
    }
}
