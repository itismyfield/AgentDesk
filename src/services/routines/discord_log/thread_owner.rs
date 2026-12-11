use super::super::provider_choice::{ProviderChoice, ProviderRoute, read_thread_parent};
use super::*;
use crate::domain::provider::ProviderKind;
use poise::serenity_prelude::ChannelId;

impl RoutineDiscordLogger {
    pub(super) async fn routine_thread_route(
        &self,
        routine_id: &str,
        agent_id: &str,
    ) -> Result<(ProviderChoice, ProviderRoute, AgentProviderChannels)> {
        let (provider, model): (Option<String>, Option<String>) =
            sqlx::query_as("SELECT provider, model FROM routines WHERE id = $1")
                .bind(routine_id)
                .fetch_optional(&*self.pool)
                .await
                .map_err(|error| anyhow!("load routine {routine_id} provider choice: {error}"))?
                .unwrap_or_default();
        let choice = ProviderChoice { provider, model };
        let channels = AgentProviderChannels::load(&self.pool, agent_id).await?;
        let route = channels.route(agent_id, &choice)?;
        Ok((choice, route, channels))
    }

    pub(super) async fn saved_thread_bot(
        &self,
        routine_id: &str,
        agent_id: &str,
        thread: ChannelId,
    ) -> Result<String> {
        let (_, route, channels) = self.routine_thread_route(routine_id, agent_id).await?;
        match self.bot_http.as_deref() {
            Some(bot_http) => {
                thread_owner_bot(bot_http, &channels, &route.provider, agent_id, thread).await
            }
            None => Ok(route.provider.as_str().to_string()),
        }
    }
}

pub(super) async fn thread_owner_bot(
    bot_http: &dyn RoutineBotHttpPort,
    channels: &AgentProviderChannels,
    preferred: &ProviderKind,
    agent_id: &str,
    thread: ChannelId,
) -> Result<String> {
    let mut readers = vec![preferred.clone()];
    readers.extend(
        channels
            .owner_providers()
            .into_iter()
            .filter(|p| p != preferred),
    );
    let mut errors = Vec::new();
    for reader in readers {
        let resolved = match resolve_routine_thread_http(bot_http, reader.as_str(), agent_id).await
        {
            Ok(resolved) => resolved,
            Err(error) => {
                errors.push(format!("{}: {error}", reader.as_str()));
                continue;
            }
        };
        let parent = match read_thread_parent(&resolved.http, thread).await {
            Ok(Some(parent)) => parent,
            Ok(None) => {
                return Err(anyhow!(
                    "saved routine discord_thread_id {thread} is not a thread"
                ));
            }
            Err(error) => {
                errors.push(format!("{}: {error}", reader.as_str()));
                continue;
            }
        };
        let (owner, _) = channels
            .registered_parent(parent.get(), Some(preferred))
            .ok_or_else(|| {
                anyhow!("agent {agent_id} does not own routine thread {thread} parent {parent}")
            })?;
        if owner == reader {
            return Ok(resolved.bot);
        }
        return Ok(
            resolve_routine_thread_http(bot_http, owner.as_str(), agent_id)
                .await?
                .bot,
        );
    }
    Err(anyhow!(
        "routine thread {thread} parent unreadable ({})",
        errors.join("; ")
    ))
}
