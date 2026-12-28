use std::collections::HashSet;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use poise::serenity_prelude as serenity;
use sqlx::PgPool;

use crate::config::decisions::DecisionsConfig;

const REFRESH: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(crate) struct Forums(Mutex<Option<(Instant, HashSet<u64>)>>);

static FORUMS: Forums = Forums(Mutex::new(None));

pub(super) fn remember(parent: u64) {
    let mut known = FORUMS.0.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, forums)) = known.as_mut() {
        forums.insert(parent);
    }
}

pub(crate) async fn load_forums(
    pool: Option<&PgPool>,
    config: &DecisionsConfig,
) -> Result<HashSet<u64>, sqlx::Error> {
    let parse = |id: &String| id.parse::<u64>().ok();
    let mut forums: HashSet<u64> = (config.forums_by_category.values())
        .filter_map(parse)
        .collect();
    if let Some(pool) = pool {
        let ready: Vec<String> = sqlx::query_scalar(
            "SELECT forum_id FROM decision_forums WHERE state = 'ready' AND forum_id IS NOT NULL",
        )
        .fetch_all(pool)
        .await?;
        forums.extend(ready.iter().filter_map(parse));
    }
    Ok(forums)
}

impl Forums {
    pub(crate) async fn contains(
        &self,
        pool: Option<&PgPool>,
        config: &DecisionsConfig,
        parent: u64,
    ) -> bool {
        let configured = |id: &String| id.parse::<u64>().ok() == Some(parent);
        if config.forums_by_category.values().any(configured) {
            return true;
        }
        let known = |fresh_only: bool| {
            let read = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            (read.as_ref())
                .filter(|(stale_at, _)| !fresh_only || Instant::now() < *stale_at)
                .map(|(_, forums)| forums.contains(&parent))
        };
        if let Some(answer) = known(true) {
            return answer;
        }
        match load_forums(pool, config).await {
            Ok(forums) => {
                let answer = forums.contains(&parent);
                *self.0.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some((Instant::now() + REFRESH, forums));
                answer
            }
            Err(error) => {
                tracing::warn!(%error, "decision forum set unread; the last known set stays");
                known(false).unwrap_or(false)
            }
        }
    }
}

fn cached_parent(
    ctx: &serenity::Context,
    message: &serenity::Message,
) -> Option<crate::domain::ids::ChannelId> {
    let guild = ctx.cache.guild(message.guild_id?)?;
    let thread = (guild.threads.iter()).find(|thread| thread.id == message.channel_id)?;
    thread
        .parent_id
        .map(crate::services::discord::id_bridge::channel_id)
}

pub(in crate::services::discord) async fn consumes(
    ctx: &serenity::Context,
    pool: Option<&PgPool>,
    message: &serenity::Message,
    parent: Option<crate::domain::ids::ChannelId>,
) -> bool {
    let Some(parent) = parent.or_else(|| cached_parent(ctx, message)) else {
        return false;
    };
    let config = crate::config::snapshot()
        .map(|config| config.discord.decisions.clone())
        .unwrap_or_default();
    if !FORUMS.contains(pool, &config, parent.get()).await {
        return false;
    }
    tracing::info!(
        channel_id = message.channel_id.get(),
        message_id = message.id.get(),
        forum_id = parent.get(),
        "message under a Decision forum kept out of agent intake"
    );
    true
}

#[cfg(test)]
#[path = "ingress_tests.rs"]
mod tests;
