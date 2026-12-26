use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::OnceLock;

use anyhow::{Result, ensure};

use super::Config;
use crate::domain::host_observation::HostKind;
use crate::services::provider_hosting::{channel_effective_tui_request, tui_binding_ids};

const CHANNELS_KEY: &str = "session_hosts.herdr.channels";
const DEFAULT_KEY: &str = "session_hosts.herdr.default_endpoint";
const TMUX_KEY: &str = "session_hosts.tmux_channels";

pub mod approval_store;
pub(crate) mod boot;
mod idle_cleanup;
pub mod migration;
pub(crate) mod projection;
mod user_default;

use boot::BOOT;
#[cfg(any(test, feature = "test-support"))]
use boot::FORCED;
pub(crate) use boot::configured_channel_ids;
#[cfg(unix)]
pub(crate) use boot::recorded_channel_endpoint;
pub use boot::{
    BootSessionHosts, ChannelEndpoint, CoreConfig, CoreSection, EndpointConfig, EndpointMode,
    HerdrSection, SessionHostsConfig, core_endpoint, has_herdr_endpoint, herdr_endpoint,
    local_cores, local_node, with_boot,
};
pub use idle_cleanup::{IdleCleanupThreshold, idle_cleanup_threshold};

fn normalized(config: &Config) -> Result<Config> {
    test_instance_validation::validate_session_hosts(config).map_err(anyhow::Error::msg)?;
    let mut effective = config.clone();
    user_default::resolve(&mut effective, || {
        std::env::var_os("HOME").map(PathBuf::from)
    })?;
    Ok(effective)
}

impl BootSessionHosts {
    pub fn from_config(config: &Config) -> Result<Self> {
        let effective = normalized(config)?;
        let assigned = validate_effective(&effective)?;
        let local_node = effective.cluster.instance_id.as_deref().map(str::trim);
        Ok(Self {
            config: effective.session_hosts.clone(),
            channels: assigned.herdr,
            cores: assigned.cores,
            local_node: local_node.filter(|id| !id.is_empty()).map(str::to_owned),
        })
    }
}

pub(crate) fn validate(config: &Config) -> Result<BTreeMap<u64, ChannelEndpoint>> {
    Ok(validate_effective(&normalized(config)?)?.herdr)
}

pub fn configure_onboarding_core(
    config: &mut Config,
    choice: Option<&str>,
    probe: impl FnOnce(HostKind, &[ChannelEndpoint]) -> Option<PathBuf>,
) -> Result<(), String> {
    let Some(choice) = choice else {
        return Ok(());
    };
    let kind = HostKind::from_label(choice).ok_or("unknown terminal engine")?;
    let effective = normalized(config).map_err(|e| e.to_string())?;
    let assigned = configured_assignments(&effective.session_hosts).map_err(|e| e.to_string())?;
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
        let kept = assigned.unassigned_tui_channels(&effective).into_iter();
        let kept = kept.map(|id| (id.to_string(), old.key.clone()));
        let hosts = &mut config.session_hosts;
        let (channels, default) = match old.host {
            HostKind::Herdr => (&mut hosts.herdr.channels, &mut hosts.herdr.default_endpoint),
            host => hosts
                .core_mut(host)
                .map(|core| (&mut core.channels, &mut core.default_endpoint))
                .ok_or("invalid previous host")?,
        };
        channels.extend(kept);
        *default = None;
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
    let mut assignments = configured_assignments(&config.session_hosts)?;
    let adapter = crate::services::session_host::policy::peer::SUPPORTED;
    user_default_platform(config, adapter)?;
    let explicit = if cfg!(unix) {
        ["claude", "codex", "antigravity"].as_slice()
    } else {
        ["claude", "codex"].as_slice()
    };
    for &channel in assignments.herdr.keys() {
        bound_as_tui(config, CHANNELS_KEY, channel, explicit)?;
    }
    for (&channel, core) in &assignments.cores {
        let key = format!("session_hosts.{}.channels", core.host.as_str());
        bound_as_tui(config, &key, channel, &["claude", "codex"])?;
    }
    if let Some(default) = assignments.default.clone() {
        for channel in assignments.unassigned_tui_channels(config) {
            bound_as_tui(config, DEFAULT_KEY, channel, &["claude", "codex"])?;
            let assigned = match default.host {
                HostKind::Herdr => &mut assignments.herdr,
                _ => &mut assignments.cores,
            };
            assigned.insert(channel, default.clone());
        }
    }
    Ok(assignments)
}

pub fn audit_tui_hosts(config: &Config) -> Result<()> {
    let effective = normalized(config)?;
    let assignments = configured_assignments(&effective.session_hosts)?;
    if assignments.default.is_none() {
        let unassigned = assignments.unassigned_tui_channels(&effective);
        ensure!(
            unassigned.is_empty(),
            "{DEFAULT_KEY} is required for unassigned Claude or Codex TUI channels: {unassigned:?}"
        );
    }
    Ok(())
}

fn user_default_platform(config: &Config, adapter: bool) -> Result<()> {
    if adapter {
        return Ok(());
    }
    let local = config.cluster.instance_id.as_deref().map(str::trim);
    let local = local.filter(|id| !id.is_empty());
    for (key, endpoint) in &config.session_hosts.herdr.endpoints {
        let remote = local.is_some_and(|id| id != endpoint.execution_node.trim());
        ensure!(
            remote,
            "session_hosts.herdr.endpoints.{key}.mode: user_default needs a loaded-image \
             adapter on its execution node and this platform has none; use a supported execution node \
             (이 플랫폼 미지원)"
        );
    }
    Ok(())
}

struct HostAssignments {
    herdr: BTreeMap<u64, ChannelEndpoint>,
    cores: BTreeMap<u64, ChannelEndpoint>,
    default: Option<ChannelEndpoint>,
}

impl HostAssignments {
    fn unassigned_tui_channels(&self, config: &Config) -> BTreeSet<u64> {
        tui_binding_ids(config)
            .flatten()
            .filter(|id| !self.herdr.contains_key(id) && !self.cores.contains_key(id))
            .collect()
    }
}

fn parse_channel_id(raw: &str, key: &str) -> Result<u64> {
    raw.trim()
        .parse::<NonZeroU64>()
        .map(NonZeroU64::get)
        .map_err(|_| anyhow::anyhow!("{key}: {raw:?} is not a channel id"))
}

fn resolve_endpoint(herdr: &HerdrSection, key: &str, at: &str) -> Result<ChannelEndpoint> {
    let endpoint = herdr
        .endpoints
        .get(key)
        .ok_or_else(|| anyhow::anyhow!("{at} names unknown endpoint {key:?}"))?;
    Ok(ChannelEndpoint {
        host: HostKind::Herdr,
        key: key.to_owned(),
        execution_node: endpoint.execution_node.trim().to_owned(),
        socket_path: endpoint.socket_path.clone(),
        herdr_home: endpoint.herdr_home.clone(),
        herdr_session: endpoint.herdr_session.clone(),
    })
}

pub fn endpoint_on_node(configured: &ChannelEndpoint, node: &str) -> Option<ChannelEndpoint> {
    if configured.execution_node == node {
        return Some(configured.clone());
    }
    with_boot(|boot| {
        let config = boot?.config();
        let herdr = config
            .herdr
            .endpoints
            .keys()
            .filter_map(|key| resolve_endpoint(&config.herdr, key, CHANNELS_KEY).ok());
        let mut matches = config
            .core_endpoints()
            .chain(herdr)
            .filter(|endpoint| endpoint.host == configured.host && endpoint.execution_node == node);
        let endpoint = matches.next()?;
        matches.next().is_none().then_some(endpoint)
    })
}

fn configured_assignments(hosts: &SessionHostsConfig) -> Result<HostAssignments> {
    let herdr = &hosts.herdr;
    for (key, endpoint) in &herdr.endpoints {
        let at = format!("session_hosts.herdr.endpoints.{key}");
        let filled = |value: &str| !value.trim().is_empty();
        ensure!(
            filled(key),
            "session_hosts.herdr.endpoints has an empty key"
        );
        ensure!(
            filled(&endpoint.execution_node),
            "{at}.execution_node is empty"
        );
        ensure!(
            filled(&endpoint.herdr_session),
            "{at}.herdr_session is empty"
        );
        ensure!(
            endpoint.socket_path.is_absolute() || endpoint.socket_path.as_os_str().is_empty(),
            "{at}.socket_path is not absolute"
        );
    }
    let mut default = herdr
        .default_endpoint
        .as_deref()
        .map(|key| resolve_endpoint(herdr, key, DEFAULT_KEY))
        .transpose()?;
    let mut channels = BTreeMap::new();
    for (raw, key) in &herdr.channels {
        let channel = parse_channel_id(raw, CHANNELS_KEY)?;
        let endpoint = resolve_endpoint(herdr, key, &format!("{CHANNELS_KEY}: channel {channel}"))?;
        ensure!(
            channels.insert(channel, endpoint).is_none(),
            "{CHANNELS_KEY}: channel {channel} is listed twice"
        );
    }
    ensure!(
        hosts.tmux_channels.is_empty(),
        "{TMUX_KEY}: tmux session hosting has been retired"
    );
    let mut cores = BTreeMap::new();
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
                default.is_none(),
                "{at}: another host is the default already"
            );
            default = Some(named(key, &at)?);
        }
        for (raw, key) in &section.channels {
            let at = format!("{at}.channels");
            let channel = parse_channel_id(raw, &at)?;
            ensure!(
                !channels.contains_key(&channel)
                    && cores.insert(channel, named(key, &at)?).is_none(),
                "{at}: channel {channel} is listed twice"
            );
        }
    }
    Ok(HostAssignments {
        herdr: channels,
        cores,
        default,
    })
}

fn bound_as_tui(config: &Config, key: &str, channel: u64, providers: &[&str]) -> Result<()> {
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
        let tui = (key == CHANNELS_KEY && cfg!(unix) && provider == "antigravity")
            || channel_effective_tui_request(config, binding, &provider);
        ensure!(
            providers.contains(&provider.as_str()) && tui,
            "{key}: channel {channel} is not a {} TUI channel",
            providers.join(" or ")
        );
    }
    ensure!(found, "{key}: channel {channel} is not registered");
    Ok(())
}

#[derive(Debug, Clone)]
pub struct BootMigration {
    candidate: BootSessionHosts,
    diagnostic: Option<migration::Diagnostic>,
    admission_stopped: bool,
}

impl BootMigration {
    pub fn restart_required(&self, config: &Config) -> bool {
        normalized(config).map_or(true, |effective| {
            self.candidate.config != effective.session_hosts
                || validate_effective(&effective).map_or(true, |assigned| {
                    assigned.default.is_some()
                        && (assigned.herdr != self.candidate.channels
                            || assigned.cores != self.candidate.cores)
                })
        })
    }

    pub fn candidate(&self) -> &BootSessionHosts {
        &self.candidate
    }

    pub fn migration(&self) -> Option<&migration::Diagnostic> {
        self.diagnostic.as_ref()
    }

    pub fn admission_stopped(&self) -> bool {
        self.admission_stopped
    }
}

static BOOT_MIGRATION: OnceLock<BootMigration> = OnceLock::new();

#[cfg(any(test, feature = "test-support"))]
pub fn install(config: &Config) -> Result<()> {
    let boot = BootSessionHosts::from_config(config)?;
    let _ = BOOT.set(boot);
    Ok(())
}

pub fn install_selected(selection: migration::HostsBootSelection) -> Result<()> {
    let (hosts, migration) = selection.into_parts();
    BOOT.get_or_init(|| {
        let _ = BOOT_MIGRATION.set(migration);
        hosts
    });
    Ok(())
}

pub fn with_boot_migration<R>(read: impl FnOnce(Option<&BootMigration>) -> R) -> R {
    #[cfg(any(test, feature = "test-support"))]
    if FORCED.with(|forced| forced.borrow().is_some()) {
        return FORCED_MIGRATION.with(|forced| read(forced.borrow().as_ref()));
    }
    read(BOOT_MIGRATION.get())
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FORCED_MIGRATION: std::cell::RefCell<Option<BootMigration>> = const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
pub struct ForcedSessionHosts(Option<BootSessionHosts>, Option<BootMigration>);

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn force_selected_for_test(selection: migration::HostsBootSelection) -> ForcedSessionHosts {
    let (hosts, metadata) = selection.into_parts();
    ForcedSessionHosts(
        FORCED.with(|forced| forced.replace(Some(hosts))),
        FORCED_MIGRATION.with(|forced| forced.replace(Some(metadata))),
    )
}

#[cfg(any(test, feature = "test-support"))]
pub fn force_for_test(local_node: Option<&str>, channels: &[(u64, &str)]) -> ForcedSessionHosts {
    force_at_for_test(local_node, channels, "/adk/herdr/agentdesk.sock", None)
}

#[cfg(any(test, feature = "test-support"))]
pub fn force_at_for_test(
    local_node: Option<&str>,
    channels: &[(u64, &str)],
    socket: impl AsRef<std::path::Path>,
    key: Option<&str>,
) -> ForcedSessionHosts {
    let endpoint = |execution_node: &str| ChannelEndpoint {
        host: HostKind::Herdr,
        key: key.map_or_else(|| format!("{execution_node}-endpoint"), str::to_owned),
        execution_node: execution_node.to_owned(),
        socket_path: socket.as_ref().into(),
        herdr_home: "/adk/herdr".into(),
        herdr_session: "agentdesk".into(),
    };
    let channels: BTreeMap<u64, ChannelEndpoint> = channels
        .iter()
        .map(|(channel, node)| (*channel, endpoint(node)))
        .collect();
    let mut config = SessionHostsConfig::default();
    for (channel, endpoint) in &channels {
        let written = EndpointConfig {
            mode: EndpointMode::UserDefault,
            execution_node: endpoint.execution_node.clone(),
            socket_path: endpoint.socket_path.clone(),
            herdr_home: endpoint.herdr_home.clone(),
            herdr_session: endpoint.herdr_session.clone(),
        };
        let herdr = &mut config.herdr;
        herdr.endpoints.insert(endpoint.key.clone(), written);
        herdr
            .channels
            .insert(channel.to_string(), endpoint.key.clone());
    }
    let boot = BootSessionHosts {
        config,
        channels,
        cores: BTreeMap::new(),
        local_node: local_node.map(str::to_owned),
    };
    ForcedSessionHosts(
        FORCED.with(|forced| forced.replace(Some(boot))),
        FORCED_MIGRATION.with(|forced| forced.take()),
    )
}

#[cfg(any(test, feature = "test-support"))]
pub fn force_config_for_test(config: &Config) -> ForcedSessionHosts {
    let boot = BootSessionHosts::from_config(config).expect("valid session_hosts");
    ForcedSessionHosts(
        FORCED.with(|forced| forced.replace(Some(boot))),
        FORCED_MIGRATION.with(|forced| forced.take()),
    )
}

#[cfg(any(test, feature = "test-support"))]
pub fn install_for_test(local_node: Option<&str>, channels: &[(u64, &str)]) {
    let forced = force_for_test(local_node, channels);
    let boot = FORCED
        .with(|forced| forced.borrow().clone())
        .expect("forced section");
    drop(forced);
    assert!(
        BOOT.set(boot).is_ok(),
        "the boot section is installed once per process"
    );
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for ForcedSessionHosts {
    fn drop(&mut self) {
        FORCED.with(|forced| *forced.borrow_mut() = self.0.take());
        FORCED_MIGRATION.with(|forced| *forced.borrow_mut() = self.1.take());
    }
}

#[cfg(test)]
#[path = "session_hosts_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "session_hosts/user_default_validator_tests.rs"]
mod user_default_validator_tests;

pub(crate) mod test_instance_validation {
    use std::path::{Component, Path};

    use super::Config;

    pub(crate) fn validate_session_hosts(config: &Config) -> Result<(), String> {
        let Some(instance) = crate::config::test_instance::current()? else {
            return Ok(());
        };
        validate_cores(config, &instance.instance_id, &instance.root)?;
        validate_hosts(config, &instance.instance_id, &instance.herdr)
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

    pub(crate) fn validate_hosts(
        config: &Config,
        instance_id: &str,
        expected: &crate::config::test_instance::HerdrHost,
    ) -> Result<(), String> {
        let hosts = &config.session_hosts.herdr;
        if config.cluster.instance_id.as_deref() != Some(instance_id)
            || hosts.endpoints.iter().any(|(key, endpoint)| {
                key != &expected.endpoint_key
                    || endpoint.execution_node != instance_id
                    || endpoint.socket_path != expected.socket
                    || endpoint.herdr_home != expected.home
                    || endpoint.herdr_session != expected.session
            })
            || hosts
                .channels
                .values()
                .any(|key| key != &expected.endpoint_key)
            || hosts
                .default_endpoint
                .as_ref()
                .is_some_and(|key| key != &expected.endpoint_key)
        {
            return Err("test Herdr configuration differs from its receipt".into());
        }
        Ok(())
    }
}
