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
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub inbound: BTreeMap<String, Vec<String>>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grok_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer_user_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publication: Option<ChannelPublication>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelPublication {
    pub guild_id: u64,
    pub reply_bot_user_id: u64,
}

pub fn is_pull(service: &str) -> bool {
    matches!(service, "pickle" | "pickle-b" | "muse")
}

impl RemoteBinding {
    pub fn personal(&self) -> bool {
        self.service == "grokbot" || is_pull(&self.service)
    }

    pub fn admits_writer(&self, author: u64, owner: Option<u64>) -> bool {
        match self.service.as_str() {
            "pickle-b" => {
                self.writer_user_id == Some(author) && owner.is_some_and(|id| id != author)
            }
            _ => owner == Some(author),
        }
    }

    fn validate_target(&self) -> Result<()> {
        let service = self.service.as_str();
        ensure!(
            match (service, self.grok_agent.as_deref()) {
                ("grokbot", Some(name)) =>
                    !name.is_empty()
                        && name.len() <= 128
                        && name == name.trim()
                        && !name.starts_with('-')
                        && !name.chars().any(char::is_control),
                ("grokbot", None) | (_, Some(_)) => false,
                _ => true,
            },
            "grokbot needs a fixed agent name"
        );
        ensure!(
            self.writer_user_id != Some(0)
                && self.writer_user_id.is_some() == (service == "pickle-b"),
            "only the secondary pickup account requires a writer"
        );
        if self.personal() {
            let slot = if service == "pickle-b" {
                "pickle"
            } else {
                service
            };
            ensure!(
                self.reply_bot.as_deref() == Some(slot),
                "remote channel needs its service reply bot"
            );
        }
        if let Some(target) = &self.publication {
            ensure!(
                is_pull(service)
                    && target.guild_id != 0
                    && target.reply_bot_user_id != 0
                    && target.reply_bot_user_id != self.ingress_bot_user_id,
                "invalid pickup publication"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Mailbox {
    pub home_node: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub grokbot_node: String,
    pub register: SocketAddr,
    pub replies: SocketAddr,
}

impl Mailbox {
    pub(crate) fn node(&self, service: &str) -> &str {
        match self.grokbot_node.trim() {
            node if service == "grokbot" && !node.is_empty() => node,
            _ => &self.home_node,
        }
    }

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
            && self.inbound.is_empty()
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
                .all(|service| matches!(service.as_str(), CALLABLE_SERVICE | "grokbot" | "pickle")),
            "remote_agents callers may only name dot, grokbot or pickle"
        );
        for (principal, agents) in &self.inbound {
            ensure!(
                principal.len() == 64
                    && principal.bytes().all(|c| c.is_ascii_hexdigit())
                    && !agents.is_empty()
                    && agents.iter().all(|id| !id.trim().is_empty()),
                "inbound work needs a principal digest and allowed agents"
            );
        }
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
        let mut targets = HashSet::new();
        for binding in &self.bindings {
            binding.validate_target()?;
            ensure!(
                !binding.personal() || targets.insert((&binding.service, &binding.grok_agent)),
                "duplicate remote channel target"
            );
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

pub fn publication(service: &str) -> Option<Publication> {
    let config = &BOOT.get()?.config;
    if service == CALLABLE_SERVICE {
        return config.publication.clone();
    }
    let binding = config.bindings.iter().find(|b| b.service == service)?;
    let target = binding.publication.as_ref()?;
    Some(Publication {
        channel_id: binding.channel_id,
        guild_id: target.guild_id,
        reply_bot_user_id: target.reply_bot_user_id,
    })
}

pub fn mailbox() -> Option<&'static Mailbox> {
    BOOT.get()?.config.mailbox.as_ref()
}

pub(crate) fn local_mailbox() -> Option<(&'static Mailbox, &'static str)> {
    let node = BOOT.get()?.node.as_str();
    let mailbox = mailbox()?;
    (mailbox.local_only() && (mailbox.home_node == node || mailbox.node("grokbot") == node))
        .then_some((mailbox, node))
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
    fn external_binding_contract() {
        use serde_json::json;
        let parse = |bindings| {
            serde_json::from_value::<RemoteAgentsConfig>(json!({
                "mailbox":{"home_node":"single-node","register":"127.0.0.1:1","replies":"127.0.0.1:2"},
                "bindings":bindings
            })).unwrap()
        };
        let mut bindings = json!([
            {"channel_id":1,"ingress_bot_user_id":6,"reply_bot":"grokbot","service":"grokbot","grok_agent":"a"},
            {"channel_id":2,"ingress_bot_user_id":6,"reply_bot":"grokbot","service":"grokbot","grok_agent":"b"},
            {"channel_id":3,"ingress_bot_user_id":6,"reply_bot":"pickle","service":"pickle"},
            {"channel_id":4,"ingress_bot_user_id":6,"reply_bot":"pickle","service":"pickle-b","writer_user_id":8},
            {"channel_id":5,"ingress_bot_user_id":6,"reply_bot":"muse","service":"muse",
             "publication":{"guild_id":9,"reply_bot_user_id":10}}
        ]);
        let config = parse(bindings.clone());
        config.validate(false).unwrap();
        for (i, b) in config.bindings.iter().enumerate() {
            assert_eq!(b.admits_writer(7, Some(7)), i != 3);
            assert_eq!(b.admits_writer(8, Some(7)), i == 3);
        }
        for (i, key, value) in [
            (0, "grok_agent", json!("b")),
            (1, "grok_agent", json!(null)),
            (2, "writer_user_id", json!(8)),
            (3, "writer_user_id", json!(null)),
            (4, "reply_bot", json!("pickle")),
            (1, "publication", bindings[4]["publication"].clone()),
        ] {
            let original = bindings[i][key].take();
            bindings[i][key] = value;
            assert!(parse(bindings.clone()).validate(false).is_err());
            bindings[i][key] = original;
        }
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
        let grok =
            parse(serde_json::json!({"mailbox": mailbox, "callers": {"grokbot": ["asker"]}}));
        grok.validate(true).unwrap();
        assert!(grok.may_call("asker", "grokbot"));
        assert!(!grok.may_call("asker", "dot"));
        assert!(!grok.may_call("family", "grokbot"));
        let pickle =
            parse(serde_json::json!({"mailbox": mailbox, "callers": {"pickle": ["reader"]}}));
        pickle.validate(true).unwrap();
        assert!(pickle.may_call("reader", "pickle"));
        assert!(!pickle.may_call("reader", "dot"));
        assert!(!listed.may_call("asker", "pickle"));
        for refused in [
            serde_json::json!({"mailbox": mailbox, "callers": {"unknown": ["asker"]}}),
            serde_json::json!({"callers": {"dot": ["asker"]}}),
        ] {
            assert!(parse(refused).validate(true).is_err());
        }
    }
}
