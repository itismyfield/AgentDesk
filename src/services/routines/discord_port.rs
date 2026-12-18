use std::sync::Arc;

use anyhow::{Result, anyhow};
use futures::future::BoxFuture;
use poise::serenity_prelude::Http;

use crate::domain::bot_role::UtilityBotRole;

pub type RoutineBotHttpResult = Result<Arc<Http>, (&'static str, String)>;

pub struct RoutineInputTarget {
    pub mention: Option<u64>,
    pub thread_http: Option<Arc<Http>>,
}

pub trait RoutineBotHttpPort: Send + Sync {
    fn input_target<'a>(
        &'a self,
        provider: &'a str,
        parent_channel_id: u64,
        thread: bool,
    ) -> BoxFuture<'a, Result<RoutineInputTarget>>;
    fn resolve<'a>(&'a self, bot: &'a str) -> BoxFuture<'a, RoutineBotHttpResult>;
}

pub(super) struct RoutineThreadHttp {
    pub(super) http: Arc<Http>,
    pub(super) bot: String,
}

pub(super) async fn resolve_routine_thread_http(
    bot_http: &dyn RoutineBotHttpPort,
    provider_name: &str,
    agent_id: &str,
) -> Result<RoutineThreadHttp> {
    let mut errors = Vec::new();
    let mut tried = Vec::new();
    for bot in [provider_name, agent_id, UtilityBotRole::Notify.alias()] {
        if bot.trim().is_empty() || tried.contains(&bot) {
            continue;
        }
        tried.push(bot);
        match bot_http.resolve(bot).await {
            Ok(http) => {
                return Ok(RoutineThreadHttp {
                    http,
                    bot: bot.to_string(),
                });
            }
            Err((_, error)) => errors.push(format!("{bot}: {error}")),
        }
    }
    Err(anyhow!(
        "no routine discord bot available ({})",
        errors.join("; ")
    ))
}
