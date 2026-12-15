//! `session_hosts`: the Herdr endpoint assignments selected at boot.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::{Once, OnceLock};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use super::Config;
use crate::services::provider_hosting::{channel_effective_tui_request, tui_binding_ids};

const CHANNELS_KEY: &str = "session_hosts.herdr.channels";
const DEFAULT_KEY: &str = "session_hosts.herdr.default_endpoint";
const TMUX_KEY: &str = "session_hosts.tmux_channels";
// The removed Claude submit guard list: an old config or env may still name it.
const RETIRED_GUARD_KEY: &str = "session_hosts.claude_guard_channels";
const RETIRED_GUARD_ENV: &str = "AGENTDESK_CLAUDE_SUBMIT_GUARD_CHANNEL_IDS";

pub mod approval_store;
mod idle_cleanup;
pub mod migration;
pub(crate) mod projection;
mod user_default;

pub use idle_cleanup::{IdleCleanupThreshold, idle_cleanup_threshold};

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
    /// Accepted only so an old config still boots; its value is never read.
    #[serde(default, rename = "claude_guard_channels", skip_serializing)]
    pub(crate) retired_guard: RetiredKey,
}

impl SessionHostsConfig {
    pub fn is_empty(&self) -> bool {
        self.herdr.is_empty() && self.tmux_channels.is_empty()
    }
}

/// Whether a retired key was present; any value it held is skipped unread.
#[derive(Debug, Clone, Copy, Default, Eq)]
pub(crate) struct RetiredKey(bool);

// Adding or removing an ignored key changes no hosting, so it is never a restart-required edit.
impl PartialEq for RetiredKey {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl<'de> Deserialize<'de> for RetiredKey {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        serde::de::IgnoredAny::deserialize(deserializer).map(|_| Self(true))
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
    config: SessionHostsConfig,
    channels: BTreeMap<u64, ChannelEndpoint>,
    local_node: Option<String>,
}

static RETIRED_WARNING: Once = Once::new();

// Config loading validates before install; both stages use this same resolution.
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
        let channels = validate_effective(&effective)?;
        let yaml = effective.session_hosts.retired_guard.0;
        let env = std::env::var_os(RETIRED_GUARD_ENV).is_some();
        if yaml || env {
            RETIRED_WARNING.call_once(|| {
                tracing::warn!(
                    key = RETIRED_GUARD_KEY,
                    env_name = RETIRED_GUARD_ENV,
                    yaml,
                    env,
                    "retired Claude submit guard setting ignored; remove it"
                );
            });
        }
        let local_node = effective.cluster.instance_id.as_deref().map(str::trim);
        Ok(Self {
            config: effective.session_hosts.clone(),
            channels,
            local_node: local_node.filter(|id| !id.is_empty()).map(str::to_owned),
        })
    }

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

    pub(super) fn retired_endpoints(&self) -> Vec<String> {
        self.config
            .herdr
            .endpoints
            .iter()
            .filter(|(_, endpoint)| endpoint.mode == EndpointMode::LegacyDedicated)
            .map(|(key, _)| key.clone())
            .collect()
    }
}

/// Every endpoint complete with absolute paths, every channel a registered TUI on a known endpoint.
pub(crate) fn validate(config: &Config) -> Result<BTreeMap<u64, ChannelEndpoint>> {
    validate_effective(&normalized(config)?)
}

fn validate_effective(config: &Config) -> Result<BTreeMap<u64, ChannelEndpoint>> {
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
    if let Some(endpoint) = &assignments.default {
        for channel in assignments.unassigned_tui_channels(config) {
            bound_as_tui(config, DEFAULT_KEY, channel, &["claude", "codex"])?;
            assignments.herdr.insert(channel, endpoint.clone());
        }
    }
    Ok(assignments.herdr)
}

/// The explicit config audit requires every Claude or Codex TUI channel to have a host policy.
pub fn audit_tui_hosts(config: &Config) -> Result<()> {
    if config.session_hosts.herdr.default_endpoint.is_none() {
        let effective = normalized(config)?;
        let unassigned =
            configured_assignments(&effective.session_hosts)?.unassigned_tui_channels(&effective);
        ensure!(
            unassigned.is_empty(),
            "{DEFAULT_KEY} is required for unassigned Claude or Codex TUI channels: {unassigned:?}"
        );
    }
    Ok(())
}

/// A user_default endpoint this node may execute needs a loaded-image adapter here; an endpoint
/// of another node is judged by that node's own boot validation.
fn user_default_platform(config: &Config, adapter: bool) -> Result<()> {
    if adapter {
        return Ok(());
    }
    let local = config.cluster.instance_id.as_deref().map(str::trim);
    let local = local.filter(|id| !id.is_empty());
    for (key, endpoint) in &config.session_hosts.herdr.endpoints {
        // An unknown node id cannot prove the endpoint runs elsewhere.
        let remote = local.is_some_and(|id| id != endpoint.execution_node.trim());
        ensure!(
            endpoint.mode != EndpointMode::UserDefault || remote,
            "session_hosts.herdr.endpoints.{key}.mode: user_default needs a loaded-image \
             adapter on its execution node and this platform has none; use a supported execution node \
             (이 플랫폼 미지원)"
        );
    }
    Ok(())
}

struct HostAssignments {
    herdr: BTreeMap<u64, ChannelEndpoint>,
    tmux: BTreeSet<u64>,
    default: Option<ChannelEndpoint>,
}

impl HostAssignments {
    fn unassigned_tui_channels(&self, config: &Config) -> BTreeSet<u64> {
        tui_binding_ids(config)
            .flatten()
            .filter(|id| !self.herdr.contains_key(id) && !self.tmux.contains(id))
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
        key: key.to_owned(),
        execution_node: endpoint.execution_node.trim().to_owned(),
        socket_path: endpoint.socket_path.clone(),
        herdr_home: endpoint.herdr_home.clone(),
        herdr_session: endpoint.herdr_session.clone(),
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
            endpoint.socket_path.is_absolute()
                || (endpoint.mode == EndpointMode::UserDefault
                    && endpoint.socket_path.as_os_str().is_empty()),
            "{at}.socket_path is not absolute"
        );
        ensure!(
            endpoint.herdr_home.is_absolute() || endpoint.mode == EndpointMode::UserDefault,
            "{at}.herdr_home is not absolute"
        );
    }
    let default = herdr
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
    let mut tmux = BTreeSet::new();
    for raw in &hosts.tmux_channels {
        let channel = parse_channel_id(raw, TMUX_KEY)?;
        ensure!(
            !channels.contains_key(&channel),
            "channel {channel} is listed in both {CHANNELS_KEY} and {TMUX_KEY}"
        );
        ensure!(
            tmux.insert(channel),
            "{TMUX_KEY}: channel {channel} is listed twice"
        );
    }
    Ok(HostAssignments {
        herdr: channels,
        tmux,
        default,
    })
}

/// The channel must be bound to an agent, and every binding of it must run as a TUI of `providers`.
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
        // The hosting resolver's own rule: a blank or unknown runtime falls back to tui_hosting.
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

/// Migration metadata stays outside the boot configuration's equality contract.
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
                || (effective.session_hosts.herdr.default_endpoint.is_some()
                    && validate_effective(&effective)
                        .map_or(true, |channels| channels != self.candidate.channels))
        })
    }

    pub fn candidate(&self) -> &BootSessionHosts {
        &self.candidate
    }

    pub fn legacy_candidate_endpoint(&self, channel: u64) -> Option<&str> {
        let key = &self.candidate.herdr_endpoint(channel)?.key;
        let endpoint = self.candidate.config.herdr.endpoints.get(key)?;
        (endpoint.mode == EndpointMode::LegacyDedicated).then_some(key.as_str())
    }

    pub fn migration(&self) -> Option<&migration::Diagnostic> {
        self.diagnostic.as_ref()
    }

    pub fn admission_stopped(&self) -> bool {
        self.admission_stopped
    }
}

static BOOT_MIGRATION: OnceLock<BootMigration> = OnceLock::new();
static BOOT: OnceLock<BootSessionHosts> = OnceLock::new();

#[cfg(any(test, feature = "test-support"))]
pub fn install(config: &Config) -> Result<()> {
    let boot = BootSessionHosts::from_config(config)?;
    let _ = BOOT.set(boot);
    Ok(())
}

pub fn install_selected(selection: migration::HostsBootSelection) -> Result<()> {
    selection.check_installable()?;
    let (hosts, migration) = selection.into_parts();
    BOOT.get_or_init(|| {
        let _ = BOOT_MIGRATION.set(migration);
        hosts
    });
    Ok(())
}

/// The boot section, or `None` before install, which configures nothing.
pub fn with_boot<R>(read: impl FnOnce(Option<&BootSessionHosts>) -> R) -> R {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(forced) = FORCED.with(|forced| forced.borrow().clone()) {
        return read(Some(&forced));
    }
    read(BOOT.get())
}

pub fn with_boot_migration<R>(read: impl FnOnce(Option<&BootMigration>) -> R) -> R {
    #[cfg(any(test, feature = "test-support"))]
    if FORCED.with(|forced| forced.borrow().is_some()) {
        return FORCED_MIGRATION.with(|forced| read(forced.borrow().as_ref()));
    }
    read(BOOT_MIGRATION.get())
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

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FORCED: std::cell::RefCell<Option<BootSessionHosts>> = const { std::cell::RefCell::new(None) };
    static FORCED_MIGRATION: std::cell::RefCell<Option<BootMigration>> = const { std::cell::RefCell::new(None) };
}

/// Replaces the boot section on this thread until dropped.
#[cfg(any(test, feature = "test-support"))]
pub struct ForcedSessionHosts(Option<BootSessionHosts>, Option<BootMigration>);

/// Installs a real selection's hosts and migration metadata on this thread until dropped.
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
    let endpoint = |execution_node: &str| ChannelEndpoint {
        key: format!("{execution_node}-endpoint"),
        execution_node: execution_node.to_owned(),
        socket_path: "/adk/herdr/agentdesk.sock".into(),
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
            mode: EndpointMode::LegacyDedicated,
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
        local_node: local_node.map(str::to_owned),
    };
    ForcedSessionHosts(
        FORCED.with(|forced| forced.replace(Some(boot))),
        FORCED_MIGRATION.with(|forced| forced.take()),
    )
}

/// Boots this thread with the section `config` validates to, until dropped.
#[cfg(any(test, feature = "test-support"))]
pub fn force_config_for_test(config: &Config) -> ForcedSessionHosts {
    let boot = BootSessionHosts::from_config(config).expect("valid session_hosts");
    ForcedSessionHosts(
        FORCED.with(|forced| forced.replace(Some(boot))),
        FORCED_MIGRATION.with(|forced| forced.take()),
    )
}

/// Fixes `channels` as the boot section of this whole process; only an isolated child may call it.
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
impl ForcedSessionHosts {
    pub fn with_mode(self, mode: EndpointMode) -> Self {
        FORCED.with(|forced| {
            if let Some(boot) = forced.borrow_mut().as_mut() {
                for endpoint in boot.config.herdr.endpoints.values_mut() {
                    endpoint.mode = mode;
                }
            }
        });
        self
    }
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
    use super::{Config, EndpointMode};

    pub(crate) fn validate_session_hosts(config: &Config) -> Result<(), String> {
        let Some(instance) = crate::config::test_instance::current()? else {
            return Ok(());
        };
        validate_hosts(config, &instance.instance_id, &instance.herdr)
    }

    pub(crate) fn validate_hosts(
        config: &Config,
        instance: &str,
        expected: &crate::config::test_instance::HerdrHost,
    ) -> Result<(), String> {
        let hosts = &config.session_hosts.herdr;
        if config.cluster.instance_id.as_deref() != Some(instance)
            || hosts.endpoints.iter().any(|(key, endpoint)| {
                endpoint.mode != EndpointMode::UserDefault
                    || key != &expected.endpoint_key
                    || endpoint.execution_node != instance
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
