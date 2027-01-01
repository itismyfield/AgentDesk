use serde::{Deserialize, Serialize};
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
    pub pick: RunPick,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunPick {
    Channel,
    Fixed,
    Auto { same_provider_only: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunAiMode {
    Channel,
    Fixed,
    Auto,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunAi {
    pub mode: RunAiMode,
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub reason: Option<String>,
}

#[derive(Clone, Copy)]
pub struct AiNames {
    pub model: fn(&ProviderKind, &str) -> Option<String>,
    pub difficulty: fn(&str) -> bool,
}

pub fn requested_choice(
    names: AiNames,
    provider: Option<&str>,
    model: Option<&str>,
    difficulty: Option<&str>,
) -> Result<ProviderChoice, String> {
    let given = |value: Option<&str>| {
        value
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    let (provider, model, difficulty) = (given(provider), given(model), given(difficulty));
    let auto = |value: &str| value.eq_ignore_ascii_case(ProviderChoice::AUTO);
    if provider.as_deref().is_some_and(auto) {
        if let Some(model) = model.filter(|model| !auto(model)) {
            return Err(format!("model '{model}' requires a fixed provider"));
        }
        if let Some(level) = difficulty
            .as_deref()
            .filter(|level| !(names.difficulty)(level))
        {
            return Err(format!("unknown difficulty '{level}'"));
        }
        return Ok(ProviderChoice {
            provider: Some(ProviderChoice::AUTO.into()),
            model: difficulty,
        });
    }
    if difficulty.is_some() {
        return Err("difficulty requires provider auto".into());
    }
    let Some(provider) = provider else {
        return match model {
            Some(_) => Err("model requires provider".into()),
            None => Ok(ProviderChoice::default()),
        };
    };
    let provider = parse_provider(&provider)?;
    let model = model
        .map(|model| {
            (names.model)(&provider, &model)
                .filter(|known| !auto(known))
                .ok_or_else(|| format!("unknown {} model '{model}'", provider.as_str()))
        })
        .transpose()?;
    Ok(ProviderChoice {
        provider: Some(provider.as_str().into()),
        model,
    })
}

pub struct AgentProviderChannels {
    bindings: AgentChannelBindings,
}

impl From<AgentChannelBindings> for AgentProviderChannels {
    fn from(bindings: AgentChannelBindings) -> Self {
        Self { bindings }
    }
}

impl AgentProviderChannels {
    pub async fn load<'e>(db: impl PgExecutor<'e>, id: &str) -> Result<Self, ProviderRouteError> {
        let bindings = load_agent_channel_bindings_on(db, id)
            .await
            .map_err(|e| {
                ProviderRouteError::Database(format!("load agent bindings for {id}: {e}"))
            })?
            .ok_or_else(|| ProviderRouteError::AgentNotFound(id.into()))?;
        Ok(bindings.into())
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
        if let Some(channel) = self.bindings.switchable_channel().filter(|id| matches(id)) {
            return self
                .bindings
                .provider_for_request(preferred, matches)
                .map(|provider| (provider, channel.to_owned()));
        }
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

    pub async fn run_route(
        &self,
        pool: &PgPool,
        agent_id: &str,
        choice: &ProviderChoice,
    ) -> Result<ProviderRoute, ProviderRouteError> {
        let mut route = self.route(agent_id, choice)?;
        if route.pick == RunPick::Fixed {
            return Ok(route);
        }
        let channel_auto = match channel_snowflake(&route.channel) {
            Some(id) => crate::db::agents::auto_channel_mode(pool, id, id)
                .await
                .map_err(|e| ProviderRouteError::Database(format!("read channel {id} AI: {e}")))?,
            None => false,
        };
        if channel_auto
            && let Some(configured) = self
                .bindings
                .configured_provider_for_channel(|id| id == route.channel)
        {
            route.provider = configured;
        }
        if channel_auto || choice.is_auto() {
            route.pick = RunPick::Auto {
                same_provider_only: self.bindings.switchable_channel().is_none(),
            };
        }
        Ok(route)
    }

    pub fn route(
        &self,
        agent_id: &str,
        choice: &ProviderChoice,
    ) -> Result<ProviderRoute, ProviderRouteError> {
        let primary = self.bindings.resolved_primary_provider_kind();
        let chosen = match choice.fixed_provider() {
            Some(name) => Some(parse_provider(name).map_err(ProviderRouteError::UnknownProvider)?),
            None => None,
        };
        let pick = match &chosen {
            Some(_) => RunPick::Fixed,
            None => RunPick::Channel,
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
                    model: choice.fixed_model().map(str::to_owned),
                    pick: RunPick::Fixed,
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
            model: choice.fixed_model().map(str::to_owned),
            pick,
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
    let route = channels.run_route(pool, agent_id, &choice).await?;
    Ok((choice, route, channels))
}

pub fn parse_provider(raw: &str) -> Result<ProviderKind, String> {
    ProviderKind::from_str(raw)
        .filter(ProviderKind::is_supported)
        .ok_or_else(|| format!("unknown provider '{}'", raw.trim()))
}
