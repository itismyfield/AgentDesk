use super::agent_channels::{deserialize_optional_u64, deserialize_optional_u64_vec};
use super::decisions;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU64;

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct DiscordConfig {
    #[serde(default)]
    pub bots: std::collections::HashMap<String, BotConfig>,
    #[serde(default)]
    pub guild_id: Option<String>,
    #[serde(
        default,
        rename = "dm_default_agent",
        deserialize_with = "ignore_retired_dm_agent",
        skip_serializing
    )]
    pub retired_dm_agent: (),
    /// Additional channel or thread IDs whose messages may be read through the API.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub message_read_channel_ids: Vec<NonZeroU64>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_u64",
        skip_serializing_if = "Option::is_none"
    )]
    pub owner_id: Option<u64>,
    #[serde(default, skip_serializing_if = "super::is_default")]
    pub decisions: decisions::DecisionsConfig,
    /// Channel IDs that receive secretary delegation guidance in their prompts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secretary_channels: Vec<String>,
}

fn ignore_retired_dm_agent<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<(), D::Error> {
    static WARNING: std::sync::Once = std::sync::Once::new();
    serde::de::IgnoredAny::deserialize(deserializer)?;
    if tracing::enabled!(tracing::Level::WARN) {
        WARNING.call_once(|| {
            tracing::warn!(
                key = "discord.dm_default_agent",
                "retired DM setting ignored"
            );
        });
    }
    Ok(())
}

impl DiscordConfig {
    pub(crate) const PROVIDER_SLOTS: [(&str, &str); 2] =
        [("provider", "command"), ("provider_2", "command_2")];

    pub fn has_unmigrated_provider_slot(&self, name: &str) -> bool {
        self.bots
            .get(name)
            .is_some_and(|bot| bot.is_unmigrated_provider_slot(name))
    }

    pub fn provider_bot(&self, secondary: bool) -> Option<(&'static str, &BotConfig)> {
        let (key, legacy) = Self::PROVIDER_SLOTS[usize::from(secondary)];
        [key, legacy]
            .into_iter()
            .filter(|name| *name == key || self.has_unmigrated_provider_slot(name))
            .find_map(|name| self.bots.get(name).map(|bot| (name, bot)))
    }

    pub fn upsert_provider_bot(
        &mut self,
        secondary: bool,
        token: &str,
        provider: &str,
    ) -> &mut BotConfig {
        let (key, legacy) = Self::PROVIDER_SLOTS[usize::from(secondary)];
        if !self.bots.contains_key(key)
            && self.has_unmigrated_provider_slot(legacy)
            && let Some(bot) = self.bots.remove(legacy)
        {
            self.bots.insert(key.to_owned(), bot);
        }
        let bot = self.bots.entry(key.to_owned()).or_default();
        bot.token = Some(token.trim().to_owned());
        bot.provider = Some(provider.trim().to_owned());
        bot
    }
}

#[derive(Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct BotConfig {
    // Issue #2047 Finding 6 — bot token must never leave the process via
    // Serialize/Debug. Settings.runtime-config and any future debug log
    // (`tracing::debug!("{:?}", state.config)`) would otherwise echo the raw
    // Discord secret. `skip_serializing` drops the field from JSON output and
    // the manual `Debug` impl below masks the value as `<redacted>`.
    #[serde(default, skip_serializing)]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "super::is_default")]
    pub auth: DiscordBotAuthConfig,
}

impl BotConfig {
    pub fn runs_provider(&self) -> bool {
        self.provider
            .as_deref()
            .is_some_and(|provider| !provider.trim().is_empty())
    }

    pub fn is_unmigrated_provider_slot(&self, name: &str) -> bool {
        let name = name.trim().to_ascii_lowercase();
        (name == "command" || name.starts_with("command_")) && self.runs_provider()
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct DiscordBotAuthConfig {
    #[serde(
        default,
        deserialize_with = "deserialize_optional_u64_vec",
        skip_serializing_if = "Option::is_none"
    )]
    pub allowed_channel_ids: Option<Vec<u64>>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_u64_vec",
        skip_serializing_if = "Option::is_none"
    )]
    pub require_mention_channel_ids: Option<Vec<u64>>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_u64_vec",
        skip_serializing_if = "Option::is_none"
    )]
    pub allowed_user_ids: Option<Vec<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_tools: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_all_users: Option<bool>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_u64_vec",
        skip_serializing_if = "Option::is_none"
    )]
    pub allowed_bot_ids: Option<Vec<u64>>,
}
