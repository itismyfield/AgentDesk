use std::net::SocketAddr;
use std::sync::OnceLock;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::services::tui_o::channel_policy::BootChannels;

pub const LOCAL_BLOCKED: &str = "channel is bound to a remote mailbox";

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RemoteAgentsConfig {
    pub bindings: Vec<RemoteBinding>,
    pub mailbox: Option<Mailbox>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteBinding {
    pub channel_id: u64,
    pub ingress_bot_user_id: u64,
    pub service: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Mailbox {
    pub home_node: String,
    pub register: SocketAddr,
    pub replies: SocketAddr,
}

impl Mailbox {
    pub(crate) fn local_only(&self) -> bool {
        self.register != self.replies
            && [self.register, self.replies]
                .iter()
                .all(|addr| addr.ip().is_loopback() && addr.port() != 0)
    }
}

impl RemoteAgentsConfig {
    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty() && self.mailbox.is_none()
    }
}

struct Boot {
    config: RemoteAgentsConfig,
    node: String,
    has_work: bool,
    postgres: bool,
}

static BOOT: OnceLock<Boot> = OnceLock::new();

pub fn install(config: &Config, has_work: bool, postgres: bool) {
    let _ = BOOT.set(Boot {
        config: config.remote_agents.clone(),
        node: if config.cluster.enabled && config.remote_agents.mailbox.is_some() {
            crate::services::cluster::node_registry::resolve_instance_id(&config.cluster)
        } else {
            "single-node".into()
        },
        has_work,
        postgres,
    });
}

pub fn binding(channel: u64) -> Option<&'static RemoteBinding> {
    BOOT.get()?
        .config
        .bindings
        .iter()
        .find(|binding| binding.channel_id == channel)
}

pub fn mailbox() -> Option<&'static Mailbox> {
    BOOT.get()?.config.mailbox.as_ref()
}

pub(crate) fn local_mailbox() -> Option<&'static Mailbox> {
    let boot = BOOT.get()?;
    mailbox().filter(|m| m.home_node == boot.node)
}

pub fn blocks_local(channel: u64, parent: Option<u64>) -> bool {
    binding(channel).is_some() || parent.is_some_and(|parent| binding(parent).is_some())
}

pub fn has_work() -> bool {
    BOOT.get().is_some_and(|boot| boot.has_work)
}

pub(crate) fn requires_storage() -> bool {
    BOOT.get().is_some_and(|boot| boot.postgres)
}

pub fn validate(config: &Config, writer: &BootChannels) -> Result<()> {
    let remote = &config.remote_agents;
    if remote.is_empty() {
        return Ok(());
    }
    ensure!(
        remote.bindings.len() <= 1
            && remote
                .mailbox
                .as_ref()
                .is_some_and(|m| !m.home_node.trim().is_empty()
                    && m.home_node == m.home_node.trim()
                    && m.local_only()
                    && (config.cluster.enabled || m.home_node == "single-node")),
        "remote_agents requires one mailbox with separate loopback addresses and at most one binding"
    );
    for binding in &remote.bindings {
        let channel = binding.channel_id;
        ensure!(
            channel != 0
                && binding.ingress_bot_user_id != 0
                && (1..=64).contains(&binding.service.len())
                && binding
                    .service
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')),
            "remote_agents binding requires nonzero Discord ids and a service name"
        );
        let id = channel.to_string();
        ensure!(
            !config.session_hosts.herdr.channels.contains_key(&id)
                && !config.session_hosts.tmux_channels.contains(&id)
                && writer.kind(channel).is_none()
                && !config
                    .agents
                    .iter()
                    .flat_map(|agent| agent.channels.iter())
                    .any(|(_, role)| role.channel_id().as_deref() == Some(id.as_str())),
            "remote_agents channel {id} overlaps a local role, host or O writer"
        );
    }
    Ok(())
}
