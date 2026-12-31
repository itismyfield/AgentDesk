use super::*;
use crate::domain::provider::ProviderKind;

#[derive(Debug)]
pub struct ThreadOwnerUnread {
    pub transient: bool,
    pub message: String,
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
    Some(thread_owner_bot(bot_http, &channels, &route.provider, &agent_id, thread).await)
}

pub(super) async fn thread_owner_bot(
    bot_http: &dyn RoutineBotHttpPort,
    channels: &AgentProviderChannels,
    preferred: &ProviderKind,
    agent_id: &str,
    thread: u64,
) -> Result<String, ThreadOwnerUnread> {
    let refused = |message: String| ThreadOwnerUnread {
        transient: false,
        message,
    };
    let target = bot_http
        .resolve(preferred.as_str())
        .await
        .map_err(|(_, message)| ThreadOwnerUnread {
            transient: true,
            message,
        })?;
    let parent = target
        .read_parent(thread)
        .await
        .map_err(|(status, message)| ThreadOwnerUnread {
            transient: !(400..500).contains(&status),
            message,
        })?
        .ok_or_else(|| {
            refused(format!(
                "saved routine discord_thread_id {thread} is not a thread"
            ))
        })?;
    channels
        .registered_parent(parent, Some(preferred))
        .ok_or_else(|| {
            refused(format!(
                "agent {agent_id} does not own routine thread {thread} parent {parent}"
            ))
        })?;
    Ok(preferred.as_str().to_owned())
}
