use super::agent_channels::{deserialize_optional_u64, discord_id};
use super::{Config, decisions};
use crate::domain::provider::{ProviderKind, retired_provider_id};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::num::NonZeroU64;

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct DiscordConfig {
    pub bots: std::collections::HashMap<String, BotConfig>,
    pub guild_id: Option<String>,
    #[serde(
        rename = "dm_default_agent",
        deserialize_with = "ignore_retired_dm_agent",
        skip_serializing
    )]
    pub retired_dm_agent: (),
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub message_read_channel_ids: Vec<NonZeroU64>,
    #[serde(
        deserialize_with = "deserialize_optional_u64",
        skip_serializing_if = "Option::is_none"
    )]
    pub owner_id: Option<u64>,
    #[serde(
        deserialize_with = "switch_agents",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub channel_ai_switch: Vec<String>,
    #[serde(skip_serializing_if = "super::is_default")]
    pub decisions: decisions::DecisionsConfig,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub secretary_channels: Vec<String>,
}

fn switch_agents<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Switch {
        Agents(Vec<String>),
        Legacy(bool),
    }
    match Switch::deserialize(d)? {
        Switch::Agents(ids) => Ok(ids),
        Switch::Legacy(false) => Ok(Vec::new()),
        Switch::Legacy(true) => Err(serde::de::Error::custom(
            "discord.channel_ai_switch: list the agent IDs to enable instead of true",
        )),
    }
}

fn ignore_retired_dm_agent<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<(), D::Error> {
    serde::de::IgnoredAny::deserialize(deserializer).map(|_| ())
}

impl DiscordConfig {
    pub const PROVIDER_SLOTS: [&'static str; 3] = ["provider", "provider_2", "provider_3"];

    pub fn upsert_provider_bot(
        &mut self,
        key: &str,
        token: &str,
        provider: &str,
    ) -> &mut BotConfig {
        let bot = self.bots.entry(key.to_owned()).or_default();
        bot.token = Some(token.trim().to_owned());
        bot.provider = Some(provider.trim().to_owned());
        bot
    }
}

pub fn agent_bot_names(config: &Config) -> HashSet<String> {
    let mut provider_keys = HashSet::new();
    let mut agent_ids = HashSet::new();
    let mut concrete_channel_ids = HashSet::new();
    let mut has_single_channel_agent = false;
    for agent in &config.agents {
        agent_ids.insert(agent.id.trim().to_ascii_lowercase());
        let mut targets = HashSet::new();
        for (provider_key, channel) in agent.channels.iter() {
            if let Some(target) = channel.target() {
                targets.insert(target);
                provider_keys.insert(provider_key.to_ascii_lowercase());
            }
            if let Some(channel_id) = channel
                .channel_id()
                .and_then(|value| value.parse::<u64>().ok())
            {
                concrete_channel_ids.insert(channel_id);
            }
        }
        has_single_channel_agent |= targets.len() == 1;
    }

    config
        .discord
        .bots
        .iter()
        .filter_map(|(name, bot)| {
            let normalized_name = name.trim().to_ascii_lowercase();
            let normalized_provider = bot
                .provider
                .as_deref()
                .map(|value| value.trim().to_ascii_lowercase());
            if normalized_provider
                .as_deref()
                .and_then(retired_provider_id)
                .is_some()
            {
                return None;
            }
            let normalized_agent = bot
                .agent
                .as_deref()
                .map(|value| value.trim().to_ascii_lowercase());
            let is_provider_named_bot = provider_keys.contains(&normalized_name);
            let is_runner_provider_bot = !config.cluster.runtime_profile.is_full()
                && normalized_provider.as_deref() == Some(normalized_name.as_str())
                && ProviderKind::from_str(&normalized_name).is_some();
            let is_provider_alias = if has_single_channel_agent
                && crate::db::agents::channel_switchable(&[], Some(config)) != Some(false)
            {
                DiscordConfig::PROVIDER_SLOTS.contains(&normalized_name.as_str())
            } else {
                matches!(normalized_name.as_str(), "provider" | "provider_2")
                    && normalized_provider
                        .as_ref()
                        .is_some_and(|p| provider_keys.contains(p))
            };
            let has_explicit_agent = normalized_agent
                .as_deref()
                .is_some_and(|agent_id| agent_ids.contains(agent_id));
            let has_agent_channel_allowlist = bot
                .auth
                .allowed_channel_ids
                .as_ref()
                .is_some_and(|ids| ids.iter().any(|id| concrete_channel_ids.contains(id)));

            (is_provider_named_bot
                || is_runner_provider_bot
                || is_provider_alias
                || has_explicit_agent
                || has_agent_channel_allowlist)
                .then(|| name.clone())
        })
        .collect()
}

#[derive(Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct BotConfig {
    #[serde(skip_serializing)]
    pub token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "super::is_default")]
    pub auth: DiscordBotAuthConfig,
}

impl BotConfig {
    pub fn runs_provider(&self) -> bool {
        self.provider
            .as_deref()
            .is_some_and(|provider| !provider.trim().is_empty())
    }
}

impl std::fmt::Debug for BotConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BotConfig")
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("provider", &self.provider)
            .field("agent", &self.agent)
            .field("auth", &self.auth)
            .finish()
    }
}

fn parse_ids(field: &str, raw: serde_json::Value) -> Vec<u64> {
    let serde_json::Value::Array(values) = raw else {
        let value = if raw.is_object() {
            "<object>".to_owned()
        } else {
            raw.to_string()
        };
        tracing::warn!(field, %value, "Discord ID 목록을 입력하세요.");
        return match field {
            "allowed_channel_ids" | "require_mention_channel_ids" => vec![0],
            _ => Vec::new(),
        };
    };
    let mut ids: Vec<_> = values.iter().filter_map(|v| discord_id(field, v)).collect();
    if ids.len() != values.len()
        && (field == "require_mention_channel_ids"
            || (field == "allowed_channel_ids" && ids.is_empty()))
    {
        ids.push(0);
    }
    ids
}

macro_rules! id_list {
    ($field:ident) => {
        fn $field<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<u64>>, D::Error> {
            let raw = Option::<serde_json::Value>::deserialize(d)?;
            Ok(raw.map(|raw| parse_ids(stringify!($field), raw)))
        }
    };
}

id_list!(allowed_channel_ids);
id_list!(require_mention_channel_ids);
id_list!(allowed_user_ids);
id_list!(allowed_bot_ids);

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct DiscordBotAuthConfig {
    #[serde(
        deserialize_with = "allowed_channel_ids",
        skip_serializing_if = "Option::is_none"
    )]
    pub allowed_channel_ids: Option<Vec<u64>>,
    #[serde(
        deserialize_with = "require_mention_channel_ids",
        skip_serializing_if = "Option::is_none"
    )]
    pub require_mention_channel_ids: Option<Vec<u64>>,
    #[serde(
        deserialize_with = "allowed_user_ids",
        skip_serializing_if = "Option::is_none"
    )]
    pub allowed_user_ids: Option<Vec<u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_tools: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_all_users: Option<bool>,
    #[serde(
        deserialize_with = "allowed_bot_ids",
        skip_serializing_if = "Option::is_none"
    )]
    pub allowed_bot_ids: Option<Vec<u64>>,
}
