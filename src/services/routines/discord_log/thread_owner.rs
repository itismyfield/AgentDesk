use super::super::provider_choice::{ProviderChoice, ProviderRoute, read_thread_parent};
use super::*;
use crate::domain::provider::ProviderKind;
use poise::serenity_prelude::ChannelId;

#[derive(Debug)]
pub struct ThreadOwnerUnread {
    pub transient: bool,
    pub message: String,
}

async fn routine_thread_route(
    pool: &PgPool,
    routine_id: &str,
    agent_id: &str,
) -> Result<(ProviderChoice, ProviderRoute, AgentProviderChannels)> {
    let (provider, model): (Option<String>, Option<String>) =
        sqlx::query_as("SELECT provider, model FROM routines WHERE id = $1")
            .bind(routine_id)
            .fetch_optional(pool)
            .await
            .map_err(|error| anyhow!("load routine {routine_id} provider choice: {error}"))?
            .unwrap_or_default();
    let choice = ProviderChoice { provider, model };
    let channels = AgentProviderChannels::load(pool, agent_id).await?;
    let route = channels.route(agent_id, &choice)?;
    Ok((choice, route, channels))
}

impl RoutineDiscordLogger {
    pub(super) async fn routine_thread_route(
        &self,
        routine_id: &str,
        agent_id: &str,
    ) -> Result<(ProviderChoice, ProviderRoute, AgentProviderChannels)> {
        routine_thread_route(&self.pool, routine_id, agent_id).await
    }

    pub(super) async fn routine_thread_bot(
        &self,
        routine_id: &str,
        agent_id: &str,
    ) -> Result<String, String> {
        let (_, route, _) = self
            .routine_thread_route(routine_id, agent_id)
            .await
            .map_err(|error| error.to_string())?;
        let candidates = routine_log_bot_candidates(Some(route.provider.as_str()), Some(agent_id));
        resolve_available_log_bot(self.bot_http.as_deref(), &candidates).await
    }
}

pub async fn routine_thread_delivery_bot(
    pool: &PgPool,
    bot_http: &dyn RoutineBotHttpPort,
    thread: u64,
) -> Option<Result<String, ThreadOwnerUnread>> {
    let unread = |message: String| ThreadOwnerUnread {
        transient: true,
        message,
    };
    let owner: Result<Option<(String, String)>, _> = sqlx::query_as(
        "SELECT id, agent_id FROM routines
         WHERE discord_thread_id = $1 AND agent_id IS NOT NULL AND status <> 'detached'
         ORDER BY updated_at DESC LIMIT 1",
    )
    .bind(thread.to_string())
    .fetch_optional(pool)
    .await;
    let (routine_id, agent_id) = match owner {
        Ok(owner) => owner?,
        Err(error) => return Some(Err(unread(error.to_string()))),
    };
    let route = routine_thread_route(pool, &routine_id, &agent_id).await;
    let (_, route, channels) = match route {
        Ok(route) => route,
        Err(error) => return Some(Err(unread(error.to_string()))),
    };
    let thread = ChannelId::new(thread);
    Some(thread_owner_bot(bot_http, &channels, &route.provider, &agent_id, thread).await)
}

pub(super) async fn thread_owner_bot(
    bot_http: &dyn RoutineBotHttpPort,
    channels: &AgentProviderChannels,
    preferred: &ProviderKind,
    agent_id: &str,
    thread: ChannelId,
) -> Result<String, ThreadOwnerUnread> {
    let refused = |message: String| ThreadOwnerUnread {
        transient: false,
        message,
    };
    let mut readers = vec![preferred.clone()];
    readers.extend(
        channels
            .owner_providers()
            .into_iter()
            .filter(|p| p != preferred),
    );
    let (mut errors, mut transient) = (Vec::new(), false);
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
                return Err(refused(format!(
                    "saved routine discord_thread_id {thread} is not a thread"
                )));
            }
            Err(error) => {
                transient |= !matches!(&error, poise::serenity_prelude::Error::Http(http)
                    if http.status_code().is_some_and(|status| status.is_client_error()));
                errors.push(format!("{}: {error}", reader.as_str()));
                continue;
            }
        };
        let (owner, _) = channels
            .registered_parent(parent.get(), Some(preferred))
            .ok_or_else(|| {
                refused(format!(
                    "agent {agent_id} does not own routine thread {thread} parent {parent}"
                ))
            })?;
        if owner == reader {
            return Ok(resolved.bot);
        }
        return resolve_routine_thread_http(bot_http, owner.as_str(), agent_id)
            .await
            .map(|owner| owner.bot)
            .map_err(|error| refused(error.to_string()));
    }
    Err(ThreadOwnerUnread {
        transient,
        message: format!(
            "routine thread {thread} parent unreadable ({})",
            errors.join("; ")
        ),
    })
}
