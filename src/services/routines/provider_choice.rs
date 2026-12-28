use sqlx::{PgExecutor, PgPool};

pub use crate::config::channel_snowflake;
use crate::db::agents::{AgentChannelBindings, load_agent_channel_bindings_on};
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRoute {
    pub provider: ProviderKind,
    pub channel: String,
    pub model: Option<String>,
}

pub struct AgentProviderChannels {
    bindings: AgentChannelBindings,
}

impl AgentProviderChannels {
    pub async fn load<'e>(db: impl PgExecutor<'e>, id: &str) -> Result<Self, ProviderRouteError> {
        let bindings = load_agent_channel_bindings_on(db, id)
            .await
            .map_err(|e| {
                ProviderRouteError::Database(format!("load agent bindings for {id}: {e}"))
            })?
            .ok_or_else(|| ProviderRouteError::AgentNotFound(id.into()))?;
        Ok(Self { bindings })
    }

    pub(super) fn primary_provider(&self) -> Option<ProviderKind> {
        self.bindings.resolved_primary_provider_kind()
    }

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
        for (name, channel) in &self.bindings.provider_channels {
            if matches(channel)
                && let Ok(provider) = parse_provider(name)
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

    pub fn owner_providers(&self) -> Vec<ProviderKind> {
        let configured = self
            .bindings
            .provider_channels
            .keys()
            .filter_map(|name| parse_provider(name).ok());
        let mut owners: Vec<ProviderKind> = self.primary_provider().into_iter().collect();
        for provider in [ProviderKind::Claude, ProviderKind::Codex]
            .into_iter()
            .chain(configured)
        {
            if !owners.contains(&provider)
                && self.bindings.bound_parent_channel(&provider).is_some()
            {
                owners.push(provider);
            }
        }
        owners
    }

    pub(super) fn choice_for(
        &self,
        agent: &str,
        registered: u64,
        choice: &ProviderChoice,
    ) -> Option<ProviderChoice> {
        let owner = self.registered_parent(registered, None);
        let owner = owner.filter(|_| choice.provider.is_none());
        let owner = owner.map(|(provider, _)| ProviderChoice {
            provider: Some(provider.as_str().into()),
            ..choice.clone()
        });
        [Some(choice.clone()), owner]
            .into_iter()
            .flatten()
            .find(|choice| {
                let route = self.route(agent, choice);
                route.is_ok_and(|route| channel_snowflake(&route.channel) == Some(registered))
            })
    }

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
                let channel = self
                    .bindings
                    .bound_parent_channel(&provider)
                    .ok_or_else(|| {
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

pub(super) async fn routine_thread_route(
    pool: &PgPool,
    routine_id: &str,
    agent_id: &str,
) -> anyhow::Result<(ProviderChoice, ProviderRoute, AgentProviderChannels)> {
    let choice: ProviderChoice =
        sqlx::query_as("SELECT provider, model FROM routines WHERE id = $1")
            .bind(routine_id)
            .fetch_optional(pool)
            .await
            .map_err(|error| anyhow::anyhow!("load routine {routine_id} provider choice: {error}"))?
            .unwrap_or_default();
    let channels = AgentProviderChannels::load(pool, agent_id).await?;
    let route = channels.route(agent_id, &choice)?;
    Ok((choice, route, channels))
}

pub fn parse_provider(raw: &str) -> Result<ProviderKind, String> {
    ProviderKind::from_str(raw)
        .filter(ProviderKind::is_supported)
        .ok_or_else(|| format!("unknown provider '{}'", raw.trim()))
}
