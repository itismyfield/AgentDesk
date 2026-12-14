use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::config::Config;
use crate::services::tui_o::channel_policy::BootChannels;

pub const LOCAL_BLOCKED: &str = "channel is bound to a remote mailbox";

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RemoteAgentsConfig {
    pub bindings: Vec<RemoteBinding>,
    pub peers: BTreeMap<String, RemotePeer>,
    pub oauth: Option<RemoteOAuth>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteBinding {
    pub channel_id: u64,
    pub ingress_bot_user_id: u64,
    pub service: RemoteService,
    pub peer: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteService {
    Dot,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RemotePeer {
    pub subject: String,
    pub mailbox_id: String,
    pub home_node: String,
    pub callback_host: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteOAuth {
    pub resource: String,
    pub issuer: String,
    pub introspection_url: String,
    pub client_id: String,
    pub client_secret_env: String,
}

impl RemoteAgentsConfig {
    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty() && self.peers.is_empty() && self.oauth.is_none()
    }

    pub fn peer_identity(&self, name: &str, peer: &RemotePeer) -> Option<String> {
        let oauth = self.oauth.as_ref()?;
        let identity = serde_json::to_vec(&(
            name,
            &oauth.issuer,
            &oauth.resource,
            &peer.subject,
            &peer.mailbox_id,
        ))
        .ok()?;
        Some(format!("{:x}", Sha256::digest(identity)))
    }
}

struct Boot {
    config: RemoteAgentsConfig,
    history: BTreeSet<u64>,
    node: String,
}

static BOOT: OnceLock<Boot> = OnceLock::new();

pub fn install(config: &Config, history: BTreeSet<u64>) {
    let _ = BOOT.set(Boot {
        config: config.remote_agents.clone(),
        history,
        node: if config.cluster.enabled && !config.remote_agents.peers.is_empty() {
            crate::services::cluster::node_registry::resolve_instance_id(&config.cluster)
        } else {
            "single-node".into()
        },
    });
}

pub fn current() -> Option<&'static RemoteAgentsConfig> {
    BOOT.get().map(|boot| &boot.config)
}

pub fn local_node() -> Option<&'static str> {
    BOOT.get().map(|boot| boot.node.as_str())
}

pub fn binding(channel: u64) -> Option<&'static RemoteBinding> {
    current()?
        .bindings
        .iter()
        .find(|binding| binding.channel_id == channel)
}

pub fn blocks_local(channel: u64, parent: Option<u64>) -> bool {
    binding(channel).is_some() || parent.is_some_and(|parent| binding(parent).is_some())
}

pub fn has_history(channel: u64) -> bool {
    BOOT.get()
        .is_some_and(|boot| boot.history.contains(&channel))
}

pub fn has_work() -> bool {
    BOOT.get()
        .is_some_and(|boot| !boot.config.is_empty() || !boot.history.is_empty())
}

fn https_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw)?;
    ensure!(
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "remote_agents requires a plain HTTPS URL"
    );
    Ok(url)
}

pub fn validate(config: &Config, writer: &BootChannels) -> Result<()> {
    let remote = &config.remote_agents;
    if remote.is_empty() {
        return Ok(());
    }
    ensure!(
        remote.bindings.len() <= 1,
        "remote_agents v1 allows one binding"
    );
    let oauth = remote
        .oauth
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("remote_agents requires OAuth"))?;
    let resource = https_url(&oauth.resource)?;
    let issuer = https_url(&oauth.issuer)?;
    let introspection = https_url(&oauth.introspection_url)?;
    ensure!(
        resource.path() == "/api/integrations/remote-agent/mcp"
            && issuer.origin() == introspection.origin()
            && !oauth.client_id.trim().is_empty()
            && !oauth.client_secret_env.is_empty()
            && oauth
                .client_secret_env
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'),
        "remote_agents OAuth configuration is invalid"
    );
    let mut subjects = BTreeSet::new();
    let mut mailboxes = BTreeSet::new();
    for (name, peer) in &remote.peers {
        ensure!(
            !name.trim().is_empty()
                && !peer.subject.trim().is_empty()
                && !peer.home_node.trim().is_empty()
                && !peer.mailbox_id.trim().is_empty()
                && !peer.callback_host.is_empty()
                && peer
                    .callback_host
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'.' | b'-'))
                && peer.callback_host.contains('.')
                && subjects.insert(&peer.subject)
                && mailboxes.insert(&peer.mailbox_id),
            "remote_agents peer configuration is invalid or ambiguous"
        );
    }
    for binding in &remote.bindings {
        let channel = binding.channel_id;
        ensure!(
            channel != 0
                && binding.ingress_bot_user_id != 0
                && remote.peers.contains_key(&binding.peer),
            "remote_agents binding requires nonzero Discord ids and a configured peer"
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
