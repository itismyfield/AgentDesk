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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingress_bot_user_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_bot: Option<String>,
    pub service: String,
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

const CHANNEL_LESS_SERVICES: [&str; 5] =
    [CALLABLE_SERVICE, "grokbot", "gemini", "duet-2", "duet-3"];
const BUILTIN_PICKUPS: [&str; 6] = ["pickle", "pickle-b", "muse", "gemini", "duet-2", "duet-3"];
const CALLABLE_SERVICES: [&str; 6] = [
    CALLABLE_SERVICE,
    "grokbot",
    "pickle",
    "gemini",
    "duet-2",
    "duet-3",
];

pub fn is_channel_less(service: &str) -> bool {
    CHANNEL_LESS_SERVICES.contains(&service)
}

pub fn pull_services() -> Vec<&'static str> {
    let mut services = BUILTIN_PICKUPS.to_vec();
    if let Some(boot) = BOOT.get() {
        services.extend(boot.config.bindings.iter().filter_map(|b| {
            (b.writer_user_id.is_some() && !BUILTIN_PICKUPS.contains(&b.service.as_str()))
                .then_some(b.service.as_str())
        }));
    }
    services
}

pub fn is_pull(service: &str) -> bool {
    pull_services().contains(&service)
}

pub fn is_hourly_pickup(service: &str) -> bool {
    matches!(service, "gemini" | "duet-2" | "duet-3")
}

pub fn request_timeout_secs(service: &str, personal: bool) -> i32 {
    if is_hourly_pickup(service) {
        7200
    } else if personal {
        2400
    } else {
        600
    }
}

impl RemoteBinding {
    pub fn personal(&self) -> bool {
        self.pickup()
    }

    fn pickup(&self) -> bool {
        self.writer_user_id.is_some() || BUILTIN_PICKUPS.contains(&self.service.as_str())
    }

    pub fn admits_writer(&self, author: u64, owner: Option<u64>) -> bool {
        owner.is_some_and(|id| {
            self.writer_user_id.unwrap_or(id) == author
                && (self.service != "pickle-b" || id != author)
        })
    }

    pub fn publication_target(&self) -> Option<Publication> {
        let channel_id = self.channel_id?;
        self.publication.as_ref().map(|target| Publication {
            channel_id,
            guild_id: target.guild_id,
            reply_bot_user_id: target.reply_bot_user_id,
        })
    }

    fn validate_target(&self, owner: Option<u64>) -> Result<()> {
        let service = self.service.as_str();
        ensure!(
            (1..=64).contains(&service.len())
                && service
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')),
            "remote_agents binding requires a valid service name"
        );
        let has_channel = self.channel_id.is_some();
        if let Some(channel) = self.channel_id {
            ensure!(
                !is_channel_less(service),
                "remote service {service} does not use a Discord channel"
            );
            ensure!(
                channel != 0 && self.ingress_bot_user_id.is_some_and(|id| id != 0),
                "remote_agents binding requires nonzero Discord ids and a service name"
            );
        } else {
            ensure!(
                self.ingress_bot_user_id.is_none()
                    && self.reply_bot.is_none()
                    && self.publication.is_none(),
                "remote_agents binding without channel_id cannot set channel fields"
            );
        }
        let writer = self.writer_user_id;
        let bot = self.reply_bot.as_deref();
        let valid = match service {
            CALLABLE_SERVICE | "grokbot" => !has_channel && writer.is_none(),
            "gemini" | "duet-2" | "duet-3" => !has_channel && (writer.is_none() || writer == owner),
            "pickle" | "muse" => {
                (writer.is_none() || writer == owner) && (!has_channel || bot == Some(service))
            }
            "pickle-b" => {
                has_channel && writer.is_some() && writer != owner && bot == Some("pickle")
            }
            _ if writer.is_some() => {
                let name = service.replace('-', "");
                service.starts_with(|c: char| c.is_ascii_lowercase())
                    && name
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                    && !matches!(
                        name.as_str(),
                        "dot"
                            | "grok"
                            | "grokbot"
                            | "pickle"
                            | "pickleb"
                            | "muse"
                            | "gemini"
                            | "duet2"
                            | "duet3"
                    )
                    && (!has_channel || bot.is_some_and(crate::domain::bot_role::is_valid_bot_name))
            }
            _ => has_channel,
        };
        ensure!(
            writer != Some(0) && valid,
            "invalid remote service, writer or reply bot"
        );
        if let Some(target) = &self.publication {
            ensure!(
                self.personal()
                    && target.guild_id != 0
                    && target.reply_bot_user_id != 0
                    && self
                        .ingress_bot_user_id
                        .is_some_and(|ingress| target.reply_bot_user_id != ingress),
                "invalid personal channel publication"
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
        self.bindings.is_empty()
            && self.mailbox.is_none()
            && self.callers.is_empty()
            && self.inbound.is_empty()
    }

    pub fn may_call(&self, agent: &str, service: &str) -> bool {
        self.callers
            .get(service)
            .is_some_and(|agents| agents.iter().any(|allowed| allowed == agent))
    }

    pub(crate) fn validate(&self, cluster_enabled: bool, owner: Option<u64>) -> Result<()> {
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
        for service in self.callers.keys() {
            ensure!(
                CALLABLE_SERVICES.contains(&service.as_str())
                    || self.bindings.iter().any(|b| b.service == *service
                        && b.pickup()
                        && owner.is_some_and(|id| b.admits_writer(id, owner))),
                "remote_agents callers require an owner-allowed external service"
            );
        }
        for (principal, agents) in &self.inbound {
            ensure!(
                principal.len() == 64
                    && principal.bytes().all(|c| c.is_ascii_hexdigit())
                    && !agents.is_empty()
                    && agents.iter().all(|id| !id.trim().is_empty()),
                "inbound work needs a principal digest and allowed agents"
            );
        }
        let mut channels = HashSet::new();
        let mut targets = BTreeMap::new();
        for binding in &self.bindings {
            binding.validate_target(owner)?;
            let unique = binding.personal() || is_channel_less(&binding.service);
            if let Some(previous) = targets.insert(&binding.service, unique) {
                ensure!(!previous && !unique, "duplicate remote channel target");
            }
            if let Some(channel) = binding.channel_id {
                ensure!(
                    channels.insert(channel),
                    "remote_agents duplicate channel_id {channel}"
                );
            }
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
        .find(|binding| binding.channel_id == Some(channel))
}

pub fn publication(scope: &str) -> Option<Publication> {
    BOOT.get()?
        .config
        .bindings
        .iter()
        .find(|b| b.service == scope)?
        .publication_target()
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
            {"channel_id":3,"ingress_bot_user_id":6,"reply_bot":"pickle","service":"pickle"},
            {"channel_id":4,"ingress_bot_user_id":6,"reply_bot":"pickle","service":"pickle-b","writer_user_id":8},
            {"channel_id":5,"ingress_bot_user_id":6,"reply_bot":"muse","service":"muse",
             "publication":{"guild_id":9,"reply_bot_user_id":10}},
            {"channel_id":6,"ingress_bot_user_id":6,"reply_bot":"reader","service":"field-notes-2","writer_user_id":7},
            {"channel_id":7,"ingress_bot_user_id":6,"reply_bot":"reader","service":"observer","writer_user_id":8},
            {"service":"dot"},
            {"service":"grokbot"},
            {"service":"gemini"},
            {"service":"duet-2","writer_user_id":7},
            {"service":"duet-3"}
        ]);
        let mut config = parse(bindings.clone());
        let owner = Some(7);
        config
            .callers
            .insert("field-notes-2".into(), vec!["reader".into()]);
        config.validate(false, owner).unwrap();
        assert!(config.may_call("reader", "field-notes-2"));
        assert!(!config.may_call("other", "field-notes-2"));
        assert!(config.bindings[0].publication_target().is_none());
        assert_eq!(
            config.bindings[2].publication_target().unwrap().channel_id,
            5
        );
        for (i, b) in config.bindings[..5].iter().enumerate() {
            assert!(b.personal());
            assert_eq!(b.admits_writer(7, owner), !matches!(i, 1 | 4));
            assert_eq!(b.admits_writer(8, owner), matches!(i, 1 | 4));
        }
        for account in ["observer", "pickle-b"] {
            config.callers.insert(account.into(), vec!["reader".into()]);
            assert!(config.validate(false, owner).is_err());
            config.callers.remove(account);
        }
        let mut alias = config.bindings[3].clone();
        alias.channel_id = Some(8);
        alias.writer_user_id = None;
        config.bindings.push(alias);
        assert!(config.validate(false, owner).is_err());
        for (i, key, value) in [
            (0, "writer_user_id", json!(8)),
            (1, "writer_user_id", json!(null)),
            (1, "channel_id", json!(null)),
            (2, "reply_bot", json!("pickle")),
            (
                2,
                "publication",
                json!({"guild_id":9,"reply_bot_user_id":6}),
            ),
            (3, "service", json!("field_Notes")),
            (3, "service", json!("grok-bot")),
            (3, "service", json!("dot")),
            (3, "service", json!("duet-2")),
            (3, "service", json!("observer")),
            (3, "writer_user_id", json!(0)),
            (3, "reply_bot", json!(null)),
            (5, "channel_id", json!(11)),
            (6, "channel_id", json!(12)),
            (7, "channel_id", json!(13)),
            (8, "channel_id", json!(14)),
            (9, "channel_id", json!(15)),
            (8, "writer_user_id", json!(8)),
            (7, "reply_bot", json!("reader")),
        ] {
            let original = bindings[i][key].take();
            bindings[i][key] = value;
            assert!(
                parse(bindings.clone()).validate(false, owner).is_err(),
                "expected invalid for index={i} key={key}"
            );
            bindings[i][key] = original;
        }
        for service in ["dot", "grokbot", "gemini", "duet-2", "duet-3"] {
            assert!(
                parse(json!([{
                    "channel_id": 99,
                    "ingress_bot_user_id": 6,
                    "reply_bot": "reader",
                    "service": service
                }]))
                .validate(false, owner)
                .is_err(),
                "expected channel binding rejection for {service}"
            );
        }
        assert!(
            serde_json::from_value::<RemoteAgentsConfig>(json!({
                "mailbox":{"home_node":"single-node","register":"127.0.0.1:1","replies":"127.0.0.1:2"},
                "publication":{"channel_id":1,"guild_id":2,"reply_bot_user_id":3}
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<RemoteBinding>(json!({
                "channel_id":1,"ingress_bot_user_id":6,"reply_bot":"grokbot",
                "service":"grokbot","grok_agent":"a"
            }))
            .is_err()
        );
    }

    #[test]
    fn external_calls_are_refused_unless_an_agent_is_listed_for_dot() {
        let mailbox = serde_json::json!({
            "home_node": "home", "register": "127.0.0.1:43101", "replies": "127.0.0.1:43102"
        });
        let parse = |value| serde_json::from_value::<RemoteAgentsConfig>(value).unwrap();
        assert!(!parse(serde_json::json!({"mailbox": mailbox})).may_call("asker", "dot"));
        for service in ["dot", "grokbot", "pickle", "gemini", "duet-2", "duet-3"] {
            let listed = parse(serde_json::json!({
                "mailbox": mailbox,
                "callers": { (service): ["asker"] }
            }));
            listed.validate(true, None).unwrap();
            assert!(listed.may_call("asker", service));
            assert!(!listed.may_call("stranger", service));
        }
        let inbound_only = parse(serde_json::json!({
            "mailbox": mailbox,
            "inbound": { ("a".repeat(64)): ["asker"] }
        }));
        inbound_only.validate(true, None).unwrap();
        for refused in [
            serde_json::json!({"mailbox": mailbox, "callers": {"unknown": ["asker"]}}),
            serde_json::json!({"mailbox": mailbox, "callers": {"pickle-b": ["asker"]}}),
            serde_json::json!({"callers": {"dot": ["asker"]}}),
        ] {
            assert!(parse(refused).validate(true, None).is_err());
        }
    }
}
