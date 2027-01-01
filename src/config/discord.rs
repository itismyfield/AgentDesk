use super::agent_channels::{deserialize_optional_u64, discord_id};
use super::decisions;
use serde::{Deserialize, Serialize};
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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub auto_reads_owner_text: Vec<String>,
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
