//! Per-routine provider and model choice: request checks, the route a run starts on, and the
//! API view of explicit versus inherited values.
use anyhow::{Result, anyhow};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
use sqlx::PgPool;

use crate::db::agents::{AgentChannelBindings, load_agent_channel_bindings_pg};
use crate::domain::provider::ProviderKind;

const MODEL_MAX_CHARS: usize = 128;

pub use super::execution_mode::ProviderChoice;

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
    pub async fn load(pool: &PgPool, agent_id: &str) -> Result<Self> {
        let bindings = load_agent_channel_bindings_pg(pool, agent_id)
            .await
            .map_err(|error| anyhow!("load agent bindings for {agent_id}: {error}"))?
            .ok_or_else(|| anyhow!("agent {agent_id} not found"))?;
        Self::with_bindings(pool, agent_id, bindings).await
    }

    pub async fn with_bindings(
        pool: &PgPool,
        agent_id: &str,
        bindings: AgentChannelBindings,
    ) -> Result<Self> {
        let configured: Option<Option<Value>> =
            sqlx::query_scalar("SELECT provider_channels FROM agents WHERE id = $1")
                .bind(agent_id)
                .fetch_optional(pool)
                .await
                .map_err(|error| anyhow!("load provider channels for {agent_id}: {error}"))?;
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
    pub(super) fn splits_providers(&self) -> bool {
        self.owner_providers().len() > 1
    }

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
    pub fn route(&self, agent_id: &str, choice: &ProviderChoice) -> Result<ProviderRoute> {
        let primary = self.bindings.resolved_primary_provider_kind();
        let chosen = match choice.provider.as_deref() {
            Some(name) => Some(parse_provider(name).map_err(|error| anyhow!(error))?),
            None => None,
        };
        let provider = match chosen {
            Some(provider) if primary.as_ref() != Some(&provider) => {
                let channel = self.channel(&provider).ok_or_else(|| {
                    anyhow!(
                        "agent {agent_id} has no {} provider channel for this routine",
                        provider.as_str()
                    )
                })?;
                return Ok(ProviderRoute {
                    provider,
                    channel,
                    model: choice.model.clone(),
                });
            }
            _ => primary
                .ok_or_else(|| anyhow!("agent {agent_id} primary provider is not configured"))?,
        };
        let channel = self
            .bindings
            .primary_channel()
            .ok_or_else(|| anyhow!("agent {agent_id} primary channel is not configured"))?;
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

fn normalize_model(raw: &str) -> Result<String, String> {
    let model = raw.trim();
    if model.is_empty() || model.chars().count() > MODEL_MAX_CHARS {
        return Err(format!("model must be 1 to {MODEL_MAX_CHARS} characters"));
    }
    if model
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err("model must not contain whitespace".into());
    }
    Ok(model.to_string())
}

/// Canonical provider id and trimmed model; a model always names the provider it belongs to.
pub fn choice_for_request(
    provider: Option<&str>,
    model: Option<&str>,
) -> Result<ProviderChoice, String> {
    let provider = provider
        .map(|raw| parse_provider(raw).map(|kind| kind.as_str().to_string()))
        .transpose()?;
    let model = model.map(normalize_model).transpose()?;
    if model.is_some() && provider.is_none() {
        return Err("model requires provider".into());
    }
    Ok(ProviderChoice { provider, model })
}

/// PATCH: omitted fields keep `current`; an explicit null clears the field.
pub fn choice_for_patch(
    provider: Option<Option<&str>>,
    model: Option<Option<&str>>,
    current: &ProviderChoice,
) -> Result<ProviderChoice, String> {
    choice_for_request(
        provider.unwrap_or(current.provider.as_deref()),
        model.unwrap_or(current.model.as_deref()),
    )
}

/// The primary agent is required for a choice; primary and fallback must each own its channel.
pub async fn refusal_for_agents(
    pool: &PgPool,
    choice: &ProviderChoice,
    agents: &[Option<&str>],
) -> Result<Option<String>> {
    if choice.provider.is_none() {
        return Ok(None);
    }
    if agents.first().copied().flatten().is_none() {
        return Ok(Some("provider requires agent_id".into()));
    }
    for agent_id in agents.iter().flatten() {
        let channels = AgentProviderChannels::load(pool, agent_id).await?;
        if let Err(error) = channels.route(agent_id, choice) {
            return Ok(Some(error.to_string()));
        }
    }
    Ok(None)
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct RoutineProviderProjection {
    provider: Option<String>,
    model: Option<String>,
    effective_provider: Option<String>,
    provider_source: &'static str,
    model_source: &'static str,
}

pub fn projection(
    choice: &ProviderChoice,
    inherited: Option<&ProviderKind>,
) -> RoutineProviderProjection {
    let source = |explicit: bool| if explicit { "explicit" } else { "inherited" };
    RoutineProviderProjection {
        provider: choice.provider.clone(),
        model: choice.model.clone(),
        effective_provider: choice
            .provider
            .clone()
            .or_else(|| inherited.map(|provider| provider.as_str().to_string())),
        provider_source: source(choice.provider.is_some()),
        model_source: source(choice.model.is_some()),
    }
}

/// The provider a routine session runs on: the started attempt's, else the routine's choice.
pub async fn session_route(
    pool: &PgPool,
    bindings: AgentChannelBindings,
    agent_id: &str,
    routine_id: &str,
    started: Option<&Value>,
) -> Result<ProviderRoute> {
    let started = started
        .and_then(|result| result.get("provider"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let provider = match started {
        Some(provider) => Some(provider),
        None => {
            sqlx::query_scalar::<_, Option<String>>("SELECT provider FROM routines WHERE id = $1")
                .bind(routine_id)
                .fetch_optional(pool)
                .await
                .map_err(|error| anyhow!("load routine {routine_id} provider: {error}"))?
                .flatten()
        }
    };
    AgentProviderChannels::with_bindings(pool, agent_id, bindings)
        .await?
        .route(
            agent_id,
            &ProviderChoice {
                provider,
                model: None,
            },
        )
}

/// Recovery keeps the started attempt's provider, including an inherited choice pinned as null.
pub async fn owned_session_route(
    pool: &PgPool,
    bindings: AgentChannelBindings,
    agent_id: &str,
    routine_id: &str,
    ownership_token: &str,
) -> Result<ProviderRoute> {
    let choice: Option<ProviderChoice> = sqlx::query_as(
        "SELECT COALESCE(result_json ->> 'provider', run_spec ->> 'provider') AS provider,
                NULL::text AS model
         FROM routine_runs WHERE routine_id = $1 AND owned_tmux_session = $2
         ORDER BY started_at DESC, id DESC LIMIT 1",
    )
    .bind(routine_id)
    .bind(ownership_token)
    .fetch_optional(pool)
    .await
    .map_err(|error| anyhow!("load routine {routine_id} owned provider: {error}"))?;
    match choice {
        Some(choice) => AgentProviderChannels::with_bindings(pool, agent_id, bindings)
            .await?
            .route(agent_id, &choice),
        None => session_route(pool, bindings, agent_id, routine_id, None).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
