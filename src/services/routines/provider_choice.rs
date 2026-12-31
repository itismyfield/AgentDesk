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
        let channel = self.bindings.primary_channel()?;
        if channel_snowflake(&channel) != Some(parent) {
            return None;
        }
        let provider = preferred.cloned().or_else(|| self.primary_provider())?;
        provider.is_supported().then_some((provider, channel))
    }

    pub fn owner_providers(&self) -> Vec<ProviderKind> {
        if self.bindings.primary_channel().is_none() {
            return Vec::new();
        }
        vec![
            ProviderKind::Claude,
            ProviderKind::Codex,
            ProviderKind::Antigravity,
        ]
    }

    pub fn route(
        &self,
        agent_id: &str,
        choice: &ProviderChoice,
    ) -> Result<ProviderRoute, ProviderRouteError> {
        let provider = choice
            .provider
            .as_deref()
            .map(parse_provider)
            .transpose()
            .map_err(ProviderRouteError::UnknownProvider)?
            .or_else(|| self.primary_provider())
            .ok_or_else(|| {
                ProviderRouteError::NotConfigured(format!(
                    "agent {agent_id} primary provider is not configured"
                ))
            })?;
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
