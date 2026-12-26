use std::collections::{BTreeMap, HashSet};
use std::net::SocketAddr;
use std::sync::OnceLock;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

pub const CALLABLE_SERVICE: &str = "dot";
pub const LOCAL_BLOCKED: &str = "channel is bound to a remote mailbox";

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RemoteAgentsConfig {
    pub bindings: Vec<RemoteBinding>,
    pub mailbox: Option<Mailbox>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publication: Option<Publication>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub callers: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Publication {
    pub channel_id: u64,
    pub guild_id: u64,
    pub reply_bot_user_id: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteBinding {
    pub channel_id: u64,
    pub ingress_bot_user_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_bot: Option<String>,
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
        self.publication.is_none()
            && self.bindings.is_empty()
            && self.mailbox.is_none()
            && self.callers.is_empty()
    }

    pub fn may_call(&self, agent: &str, service: &str) -> bool {
        self.callers
            .get(service)
            .is_some_and(|agents| agents.iter().any(|allowed| allowed == agent))
    }

    pub(crate) fn validate(&self, cluster_enabled: bool) -> Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        ensure!(
            self.mailbox
                .as_ref()
                .is_some_and(|m| !m.home_node.trim().is_empty()
                    && m.home_node == m.home_node.trim()
                    && m.local_only()
                    && (cluster_enabled || m.home_node == "single-node")),
            "remote_agents requires one mailbox with separate loopback addresses"
        );
        ensure!(
            self.callers
                .keys()
                .all(|service| service == CALLABLE_SERVICE),
            "remote_agents callers may only name the {CALLABLE_SERVICE} service"
        );
        if let Some(p) = &self.publication {
            ensure!(
                p.guild_id != 0
                    && p.reply_bot_user_id != 0
                    && self.bindings.iter().any(|b| b.channel_id == p.channel_id
                        && b.service == CALLABLE_SERVICE
                        && b.reply_bot
                            .as_deref()
                            .is_some_and(crate::domain::bot_role::is_valid_bot_name)
                        && b.ingress_bot_user_id != p.reply_bot_user_id),
                "publication requires a dedicated dot binding"
            );
        }
        let mut channels = HashSet::new();
        for binding in &self.bindings {
            let channel = binding.channel_id;
            ensure!(
                channels.insert(channel),
                "remote_agents duplicate channel_id {channel}"
            );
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
        }
        Ok(())
    }
}

struct Boot {
    config: RemoteAgentsConfig,
    node: String,
    has_work: bool,
    postgres: bool,
}

static BOOT: OnceLock<Boot> = OnceLock::new();

pub(crate) fn install(config: &RemoteAgentsConfig, node: String, has_work: bool, postgres: bool) {
    let _ = BOOT.set(Boot {
        config: config.clone(),
        node,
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

pub fn publication() -> Option<&'static Publication> {
    BOOT.get()?.config.publication.as_ref()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_bindings_require_distinct_channels() {
        let mut config: RemoteAgentsConfig = serde_json::from_value(serde_json::json!({
            "bindings": [
                {"channel_id": 1, "ingress_bot_user_id": 3, "service": "dot"},
                {"channel_id": 2, "ingress_bot_user_id": 3, "service": "grokbot"}
            ],
            "mailbox": {
                "home_node": "home",
                "register": "127.0.0.1:43101",
                "replies": "127.0.0.1:43102"
            }
        }))
        .unwrap();
        config.validate(true).unwrap();
        config.publication = Some(Publication {
            channel_id: 1,
            guild_id: 4,
            reply_bot_user_id: 5,
        });
        assert!(config.validate(true).is_err());
        config.bindings[0].reply_bot = Some("dedicated".into());
        config.validate(true).unwrap();
        config.bindings[0].service = "other".into();
        assert!(config.validate(true).is_err());
        config.publication = None;
        config.bindings[1].channel_id = 1;
        assert!(config.validate(true).is_err());
    }

    #[test]
    fn external_calls_are_refused_unless_an_agent_is_listed_for_dot() {
        let mailbox = serde_json::json!({
            "home_node": "home", "register": "127.0.0.1:43101", "replies": "127.0.0.1:43102"
        });
        let parse = |value| serde_json::from_value::<RemoteAgentsConfig>(value).unwrap();
        assert!(!parse(serde_json::json!({"mailbox": mailbox})).may_call("asker", "dot"));
        let listed = parse(serde_json::json!({"mailbox": mailbox, "callers": {"dot": ["asker"]}}));
        listed.validate(true).unwrap();
        assert!(listed.may_call("asker", "dot"));
        assert!(!listed.may_call("stranger", "dot"));
        assert!(!listed.may_call("asker", "grokbot"));
        for refused in [
            serde_json::json!({"mailbox": mailbox, "callers": {"grokbot": ["asker"]}}),
            serde_json::json!({"callers": {"dot": ["asker"]}}),
        ] {
            assert!(parse(refused).validate(true).is_err());
        }
    }
}
