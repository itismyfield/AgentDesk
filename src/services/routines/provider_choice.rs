use serde_json::Value;
use sqlx::PgPool;

use crate::db::agents::{AgentChannelBindings, load_agent_channel_bindings_pg};
use crate::domain::provider::ProviderKind;

pub use super::execution_mode::ProviderChoice;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub enum ProviderRouteError {
    #[error("agent {0} not found")]
    AgentNotFound(String),
    NotConfigured(String),
    MissingProviderChannel(String),
    UnknownProvider(String),
    Database(String),
}

/// Provider, owning channel and model a routine turn starts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRoute {
    pub provider: ProviderKind,
    pub channel: String,
    pub model: Option<String>,
}

/// An agent's channel bindings plus the provider-keyed config channels mirrored into `agents`.
pub struct AgentProviderChannels {
    bindings: AgentChannelBindings,
    configured: Option<Value>,
}

impl AgentProviderChannels {
    pub async fn load(pool: &PgPool, agent_id: &str) -> Result<Self, ProviderRouteError> {
        let bindings = load_agent_channel_bindings_pg(pool, agent_id)
            .await
            .map_err(|error| {
                ProviderRouteError::Database(format!("load agent bindings for {agent_id}: {error}"))
            })?
            .ok_or_else(|| ProviderRouteError::AgentNotFound(agent_id.into()))?;
        Self::with_bindings(pool, agent_id, bindings).await
    }

    pub async fn with_bindings(
        pool: &PgPool,
        agent_id: &str,
        bindings: AgentChannelBindings,
    ) -> Result<Self, ProviderRouteError> {
        let configured: Option<Option<Value>> =
            sqlx::query_scalar("SELECT provider_channels FROM agents WHERE id = $1")
                .bind(agent_id)
                .fetch_optional(pool)
                .await
                .map_err(|error| {
                    ProviderRouteError::Database(format!(
                        "load provider channels for {agent_id}: {error}"
                    ))
                })?;
        Ok(Self {
            bindings,
            configured: configured.flatten(),
        })
    }

    /// A channel the agent owns for `provider`; another provider's channel never stands in.
    fn channel(&self, provider: &ProviderKind) -> Option<String> {
        let owned = self
            .bindings
            .provider_specific_channel(provider)
            .filter(|channel| {
                self.bindings
                    .provider_for_channel(|candidate| candidate == channel)
                    .as_ref()
                    == Some(provider)
            });
        owned.or_else(|| {
            let configured = self.configured.as_ref()?.get(provider.as_str())?.as_str()?;
            Some(configured.trim().to_string()).filter(|channel| !channel.is_empty())
        })
    }

    pub(super) fn primary_provider(&self) -> Option<ProviderKind> {
        self.bindings.resolved_primary_provider_kind()
    }

    /// Resolve the Discord parent against this agent's provider registrations. A parent several
    /// providers share belongs to `preferred` only when it is one of them.
    pub fn registered_parent(
        &self,
        parent: u64,
        preferred: Option<&ProviderKind>,
    ) -> Option<(ProviderKind, String)> {
        let matches = |channel: &str| channel_snowflake(channel) == Some(parent);
        let mut owners: Vec<(ProviderKind, String)> = Vec::new();
        let mut own = |provider: ProviderKind, channel: &str| {
            if !owners.iter().any(|(prior, _)| prior == &provider) {
                owners.push((provider, channel.trim().to_owned()));
            }
        };
        for (name, value) in self
            .configured
            .as_ref()
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            if let (Ok(provider), Some(channel)) =
                (parse_provider(name), value.as_str().filter(|c| matches(c)))
            {
                own(provider, channel);
            }
        }
        if let Some(channel) = self
            .bindings
            .all_channels()
            .into_iter()
            .find(|c| matches(c))
        {
            match self.bindings.provider_for_channel(matches) {
                Some(provider) => own(provider, &channel),
                // Only explicit provider columns count; a legacy primary never stands in for one.
                None => {
                    let bindings = &self.bindings;
                    let column = |value: &Option<String>| value.as_deref().is_some_and(&matches);
                    if column(&bindings.discord_channel_cc) {
                        own(ProviderKind::Claude, &channel);
                    }
                    if column(&bindings.discord_channel_cdx)
                        || column(&bindings.discord_channel_alt)
                    {
                        own(ProviderKind::Codex, &channel);
                    }
                }
            }
        }
        match owners.len() {
            1 => owners.pop(),
            _ => {
                let preferred = preferred?;
                owners
                    .into_iter()
                    .find(|(provider, _)| provider == preferred)
            }
        }
    }

    /// More than one provider owns a channel here, so one bot's refusal proves no owner.
    pub(super) fn owner_providers(&self) -> Vec<ProviderKind> {
        let configured = self
            .configured
            .as_ref()
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|map| map.keys())
            .filter_map(|name| parse_provider(name).ok());
        let mut owners: Vec<ProviderKind> = self.primary_provider().into_iter().collect();
        for provider in [ProviderKind::Claude, ProviderKind::Codex]
            .into_iter()
            .chain(configured)
        {
            if !owners.contains(&provider) && self.channel(&provider).is_some() {
                owners.push(provider);
            }
        }
        owners
    }

    /// No choice keeps the primary provider and channel; a chosen provider without a channel of
    /// its own fails instead of running on another provider.
    pub fn route(
        &self,
        agent_id: &str,
        choice: &ProviderChoice,
    ) -> Result<ProviderRoute, ProviderRouteError> {
        let primary = self.bindings.resolved_primary_provider_kind();
        let chosen = match choice.provider.as_deref() {
            Some(name) => Some(parse_provider(name).map_err(ProviderRouteError::UnknownProvider)?),
            None => None,
        };
        let provider = match chosen {
            Some(provider) if primary.as_ref() != Some(&provider) => {
                let channel = self.channel(&provider).ok_or_else(|| {
                    ProviderRouteError::MissingProviderChannel(format!(
                        "agent {agent_id} has no {} provider channel for this routine",
                        provider.as_str()
                    ))
                })?;
                return Ok(ProviderRoute {
                    provider,
                    channel,
                    model: choice.model.clone(),
                });
            }
            _ => primary.ok_or_else(|| {
                ProviderRouteError::NotConfigured(format!(
                    "agent {agent_id} primary provider is not configured"
                ))
            })?,
        };
        let channel = self.bindings.primary_channel().ok_or_else(|| {
            ProviderRouteError::NotConfigured(format!(
                "agent {agent_id} primary channel is not configured"
            ))
        })?;
        Ok(ProviderRoute {
            provider,
            channel,
            model: choice.model.clone(),
        })
    }
}

pub(super) fn channel_snowflake(channel: &str) -> Option<u64> {
    let channel = channel.trim();
    crate::config::resolve_channel_alias(channel)
        .or_else(|| channel.parse().ok())
        .filter(|id| *id != 0)
}

/// Read Discord's parent relation. A failed lookup remains distinct from a non-thread.
pub async fn read_thread_parent(
    http: &poise::serenity_prelude::Http,
    thread: poise::serenity_prelude::ChannelId,
) -> Result<Option<poise::serenity_prelude::ChannelId>, poise::serenity_prelude::Error> {
    use poise::serenity_prelude::{Channel, ChannelType};
    match thread.to_channel(http).await? {
        Channel::Guild(channel)
            if channel.id == thread
                && matches!(
                    channel.kind,
                    ChannelType::PublicThread
                        | ChannelType::PrivateThread
                        | ChannelType::NewsThread
                ) =>
        {
            Ok(channel.parent_id.filter(|parent| *parent != thread))
        }
        _ => Ok(None),
    }
}

pub fn parse_provider(raw: &str) -> Result<ProviderKind, String> {
    ProviderKind::from_str(raw)
        .filter(ProviderKind::is_supported)
        .ok_or_else(|| format!("unknown provider '{}'", raw.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn channels(
        provider: &str,
        id: Option<&str>,
        cc: Option<&str>,
        configured: Value,
    ) -> AgentProviderChannels {
        let bindings = AgentChannelBindings {
            provider: Some(provider.into()),
            discord_channel_id: id.map(str::to_string),
            discord_channel_cc: cc.map(str::to_string),
            ..AgentChannelBindings::default()
        };
        AgentProviderChannels {
            bindings,
            configured: Some(configured),
        }
    }

    #[test]
    fn a_chosen_provider_runs_only_on_a_channel_of_its_own() {
        let route = |agent: &AgentProviderChannels, provider: &str| {
            let choice = ProviderChoice {
                provider: Some(provider.into()),
                model: None,
            };
            agent
                .route("agent", &choice)
                .map(|route| (route.provider, route.channel))
        };
        // The Claude lookup falls back to the primary column, which here is the Antigravity channel.
        let antigravity = channels("antigravity", Some("9"), None, json!({}));
        assert!(route(&antigravity, "claude").is_err());
        let claude = channels("claude", None, Some("1"), json!({"antigravity": "3"}));
        assert_eq!(
            route(&claude, "antigravity").unwrap(),
            (ProviderKind::Antigravity, "3".into())
        );
        assert!(route(&claude, "gemini").is_err());
    }
}
