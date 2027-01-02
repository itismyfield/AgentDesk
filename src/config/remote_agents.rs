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

const BUILTIN_PICKUPS: [&str; 4] = ["pickle", "pickle-b", "muse", "gemini"];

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
        self.service == "grokbot" || self.pickup()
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

    pub fn publication_scope(&self) -> String {
        match &self.grok_agent {
            Some(agent) => {
                let bot = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_OID, agent.as_bytes());
                format!("{}:{bot}", self.service)
            }
            None => self.service.clone(),
        }
    }

    pub fn publication_target(&self) -> Option<Publication> {
        self.publication.as_ref().map(|target| Publication {
            channel_id: self.channel_id,
            guild_id: target.guild_id,
            reply_bot_user_id: target.reply_bot_user_id,
        })
    }

    fn validate_target(&self, owner: Option<u64>) -> Result<()> {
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
        let writer = self.writer_user_id;
        let bot = self.reply_bot.as_deref();
        let valid = match service {
            "grokbot" => writer.is_none() && bot == Some(service),
            "pickle" | "muse" => (writer.is_none() || writer == owner) && bot == Some(service),
            "pickle-b" => writer.is_some() && writer != owner && bot == Some("pickle"),
            "gemini" => {
                (writer.is_none() || writer == owner)
                    && bot.is_some_and(crate::domain::bot_role::is_valid_bot_name)
                    && self.publication.is_none()
            }
            _ if writer.is_some() => {
                let name = service.replace('-', "");
                service.starts_with(|c: char| c.is_ascii_lowercase())
                    && name
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                    && !matches!(
                        name.as_str(),
                        "dot" | "grok" | "grokbot" | "pickle" | "pickleb" | "muse"
                    )
                    && bot.is_some_and(crate::domain::bot_role::is_valid_bot_name)
            }
            _ => true,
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
                    && target.reply_bot_user_id != self.ingress_bot_user_id,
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
                matches!(service.as_str(), CALLABLE_SERVICE | "grokbot" | "pickle")
                    || self.bindings.iter().any(|b| b.service == *service
                        && b.pickup()
                        && owner.is_some_and(|id| b.admits_writer(id, owner))),
                "remote_agents callers require dot, grokbot or an owner pickup account"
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
        let mut targets = BTreeMap::new();
        for binding in &self.bindings {
            binding.validate_target(owner)?;
            let key = (&binding.service, &binding.grok_agent);
            if let Some(previous) = targets.insert(key, binding.personal()) {
                ensure!(
                    !previous && !binding.personal(),
                    "duplicate remote channel target"
                );
            }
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

pub fn publication(scope: &str) -> Option<Publication> {
    let config = &BOOT.get()?.config;
    if scope == CALLABLE_SERVICE {
        return config.publication.clone();
    }
    config
        .bindings
        .iter()
        .find(|b| b.publication_scope() == scope)?
        .publication_target()
}

pub(crate) fn grokbot_publications() -> Vec<(&'static str, String, Publication)> {
    let bindings = BOOT.get().map(|boot| boot.config.bindings.as_slice());
    bindings
        .unwrap_or_default()
        .iter()
        .filter(|b| b.service == "grokbot")
        .filter_map(|b| {
            let agent = b.grok_agent.as_deref()?;
            Some((agent, b.publication_scope(), b.publication_target()?))
        })
        .collect()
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
            {"channel_id":2,"ingress_bot_user_id":6,"reply_bot":"grokbot","service":"grokbot","grok_agent":"b",
             "publication":{"guild_id":9,"reply_bot_user_id":10}},
            {"channel_id":3,"ingress_bot_user_id":6,"reply_bot":"pickle","service":"pickle"},
            {"channel_id":4,"ingress_bot_user_id":6,"reply_bot":"pickle","service":"pickle-b","writer_user_id":8},
            {"channel_id":5,"ingress_bot_user_id":6,"reply_bot":"muse","service":"muse",
             "publication":{"guild_id":9,"reply_bot_user_id":10}},
            {"channel_id":6,"ingress_bot_user_id":6,"reply_bot":"reader","service":"field-notes-2","writer_user_id":7},
            {"channel_id":7,"ingress_bot_user_id":6,"reply_bot":"reader","service":"observer","writer_user_id":8}
        ]);
        let mut config = parse(bindings.clone());
        let owner = Some(7);
        config
            .callers
            .insert("field-notes-2".into(), vec!["reader".into()]);
        config.validate(false, owner).unwrap();
        assert!(config.may_call("reader", "field-notes-2"));
        assert!(!config.may_call("other", "field-notes-2"));
        let grok = &config.bindings[..2];
        assert_ne!(grok[0].publication_scope(), grok[1].publication_scope());
        assert!(grok[0].publication_target().is_none());
        assert_eq!(grok[1].publication_target().unwrap().channel_id, 2);
        for (i, b) in config.bindings.iter().enumerate() {
            assert!(b.personal());
            assert_eq!(b.admits_writer(7, owner), !matches!(i, 3 | 6));
            assert_eq!(b.admits_writer(8, owner), matches!(i, 3 | 6));
        }
        for account in ["observer", "pickle-b"] {
            config.callers.insert(account.into(), vec!["reader".into()]);
            assert!(config.validate(false, owner).is_err());
            config.callers.remove(account);
        }
        let mut alias = config.bindings[5].clone();
        alias.channel_id = 8;
        alias.writer_user_id = None;
        config.bindings.push(alias);
        assert!(config.validate(false, owner).is_err());
        for (i, key, value) in [
            (0, "grok_agent", json!("b")),
            (1, "grok_agent", json!(null)),
            (2, "writer_user_id", json!(8)),
            (3, "writer_user_id", json!(null)),
            (4, "reply_bot", json!("pickle")),
            (5, "service", json!("field_Notes")),
            (5, "service", json!("grok-bot")),
            (5, "service", json!("dot")),
            (5, "service", json!("observer")),
            (5, "writer_user_id", json!(0)),
            (5, "reply_bot", json!(null)),
            (
                1,
                "publication",
                json!({"guild_id":9,"reply_bot_user_id":6}),
            ),
        ] {
            let original = bindings[i][key].take();
            bindings[i][key] = value;
            assert!(parse(bindings.clone()).validate(false, owner).is_err());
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
        listed.validate(true, None).unwrap();
        assert!(listed.may_call("asker", "dot"));
        assert!(!listed.may_call("stranger", "dot"));
        assert!(!listed.may_call("asker", "grokbot"));
        let grok =
            parse(serde_json::json!({"mailbox": mailbox, "callers": {"grokbot": ["asker"]}}));
        grok.validate(true, None).unwrap();
        assert!(grok.may_call("asker", "grokbot"));
        assert!(!grok.may_call("asker", "dot"));
        assert!(!grok.may_call("family", "grokbot"));
        let pickle =
            parse(serde_json::json!({"mailbox": mailbox, "callers": {"pickle": ["reader"]}}));
        pickle.validate(true, None).unwrap();
        assert!(pickle.may_call("reader", "pickle"));
        assert!(!pickle.may_call("reader", "dot"));
        assert!(!listed.may_call("asker", "pickle"));
        for refused in [
            serde_json::json!({"mailbox": mailbox, "callers": {"unknown": ["asker"]}}),
            serde_json::json!({"callers": {"dot": ["asker"]}}),
        ] {
            assert!(parse(refused).validate(true, None).is_err());
        }
    }
}
