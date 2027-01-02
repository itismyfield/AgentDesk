use super::agent_channels::{deserialize_optional_u64, discord_id};
use super::decisions;
use crate::domain::provider::ProviderKind;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

pub const AUTO_EFFORT_LEVELS: [&str; 6] = ["low", "medium", "high", "xhigh", "max", "ultra"];
const AUTO_DIFFICULTY_KEYS: [&str; 4] = ["하", "중", "상", "극상"];
const DEFAULT_AUTO_SIMILAR_LEAD: f64 = 5.0;
const DEFAULT_AUTO_WORK_AGENTS: [&str; 5] = [
    "adk-dashboard",
    "project-agentdesk",
    "project-agentmanager",
    "mobile-dive",
    "wtfw",
];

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
    pub auto_models: AutoModelsConfig,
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

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AutoModelsConfig {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, AutoProviderTiersConfig>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub difficulties: BTreeMap<String, AutoDifficultyConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_agents: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub similar_lead: Option<f64>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct AutoProviderTiersConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id_prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub highest_requires_work: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub middle: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub highest: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct AutoDifficultyConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(
        deserialize_with = "deserialize_nullable_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub effort: Option<Option<String>>,
    #[serde(
        deserialize_with = "deserialize_nullable_string",
        skip_serializing_if = "Option::is_none"
    )]
    pub first_company: Option<Option<String>>,
}

fn deserialize_nullable_string<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(deserializer).map(Some)
}

impl AutoModelsConfig {
    pub fn provider_override(&self, provider: &ProviderKind) -> Option<&AutoProviderTiersConfig> {
        self.providers
            .iter()
            .find(|(key, _)| ProviderKind::from_str(key).as_ref() == Some(provider))
            .map(|(_, value)| value)
    }

    pub fn is_work_agent(&self, agent: &str) -> bool {
        match &self.work_agents {
            Some(agents) => agents.iter().any(|id| id.trim() == agent),
            None => {
                DEFAULT_AUTO_WORK_AGENTS.contains(&agent)
                    || agent.starts_with("ch-") && !agent.ends_with("-reviewer")
            }
        }
    }

    pub fn effective_similar_lead(&self) -> f64 {
        self.similar_lead.unwrap_or(DEFAULT_AUTO_SIMILAR_LEAD)
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        let mut seen_providers = BTreeSet::new();
        for (key, tiers) in &self.providers {
            let provider = (key.trim() == key.as_str())
                .then(|| ProviderKind::from_str(key))
                .flatten()
                .ok_or_else(|| {
                    anyhow::anyhow!("discord.auto_models.providers: unknown provider '{key}'")
                })?;
            let canonical = provider.descriptor().map_err(anyhow::Error::msg)?.id;
            anyhow::ensure!(
                seen_providers.insert(canonical),
                "discord.auto_models.providers: duplicate provider '{canonical}'"
            );
            if let Some(prefix) = &tiers.id_prefix {
                anyhow::ensure!(
                    !prefix.trim().is_empty()
                        && !prefix.chars().any(|c| c.is_whitespace() || c.is_control()),
                    "discord.auto_models.providers.{key}.id_prefix must not be empty or contain whitespace or control characters"
                );
            }
            for (tier_name, families) in [("middle", &tiers.middle), ("highest", &tiers.highest)] {
                for family in families.iter().flatten() {
                    anyhow::ensure!(
                        !family.trim().is_empty()
                            && !family.chars().any(|c| c.is_whitespace() || c.is_control()),
                        "discord.auto_models.providers.{key}.{tier_name} must not contain an empty, whitespace, or control-character model family"
                    );
                }
            }
        }
        for (difficulty, rule) in &self.difficulties {
            anyhow::ensure!(
                AUTO_DIFFICULTY_KEYS.contains(&difficulty.as_str()),
                "discord.auto_models.difficulties: unknown difficulty '{difficulty}' (expected one of: {})",
                AUTO_DIFFICULTY_KEYS.join(", ")
            );
            if let Some(tier) = &rule.tier {
                anyhow::ensure!(
                    matches!(tier.as_str(), "middle" | "highest"),
                    "discord.auto_models.difficulties.{difficulty}.tier: invalid tier '{tier}' (expected middle or highest)"
                );
            }
            if let Some(Some(level)) = &rule.effort {
                anyhow::ensure!(
                    AUTO_EFFORT_LEVELS.contains(&level.as_str()),
                    "discord.auto_models.difficulties.{difficulty}.effort: invalid effort '{level}' (expected one of: {})",
                    AUTO_EFFORT_LEVELS.join(", ")
                );
            }
            if let Some(Some(company)) = &rule.first_company {
                let valid =
                    company.trim() == company.as_str() && ProviderKind::from_str(company).is_some();
                anyhow::ensure!(
                    valid,
                    "discord.auto_models.difficulties.{difficulty}.first_company: unknown provider '{company}'"
                );
            }
        }
        for agent in self.work_agents.iter().flatten() {
            anyhow::ensure!(
                !agent.trim().is_empty()
                    && agent.trim() == agent.as_str()
                    && !agent.chars().any(char::is_control),
                "discord.auto_models.work_agents must not contain an empty, padded, or control-character agent id"
            );
        }
        if let Some(lead) = self.similar_lead {
            anyhow::ensure!(
                lead.is_finite() && (0.0..=100.0).contains(&lead),
                "discord.auto_models.similar_lead must be a finite number in 0..=100"
            );
        }
        Ok(())
    }
}
