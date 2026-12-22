use std::sync::Arc;

use anyhow::{Result, anyhow};
use futures::future::BoxFuture;
use poise::serenity_prelude::Http;

use super::store::RoutineStore;
use crate::domain::bot_role::UtilityBotRole;

pub type RoutineBotHttpResult = Result<Arc<Http>, (&'static str, String)>;

pub struct RoutineInputTarget {
    pub owner_http: Arc<Http>,
}

pub struct RoutineInputClaim {
    pub(super) store: RoutineStore,
    pub(super) run_id: String,
}

impl RoutineInputClaim {
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(store: RoutineStore, run_id: String) -> Self {
        Self { store, run_id }
    }

    pub async fn check(&self) -> Result<()> {
        if !self.store.input_admission_live(&self.run_id).await? {
            anyhow::bail!("routine input claim is no longer live");
        }
        Ok(())
    }
}

pub struct RoutineTurnStartRequest {
    pub admission: RoutineInputClaim,
    pub provider: String,
    pub parent_channel_id: u64,
    pub channel_id: u64,
    pub prompt: String,
    pub origin_id: String,
}

impl RoutineTurnStartRequest {
    pub const SOURCE: &str = "routine-runtime";

    pub fn metadata(&self) -> serde_json::Value {
        serde_json::json!({"human_input": {"origin_id": self.origin_id}})
    }
}

pub struct RoutineTurnStartOutcome {
    pub turn_id: String,
    pub status: RoutineTurnStartStatus,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RoutineTurnStartStatus {
    Started,
    Accepted,
    Queued,
    Injected,
}

impl RoutineTurnStartStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Accepted => "accepted",
            Self::Queued => "queued",
            Self::Injected => "injected",
        }
    }
}

pub trait RoutineBotHttpPort: Send + Sync {
    fn input_target<'a>(
        &'a self,
        provider: &'a str,
        parent_channel_id: u64,
        thread: bool,
    ) -> BoxFuture<'a, Result<RoutineInputTarget>>;
    fn post_notice<'a>(
        &'a self,
        target: &'a RoutineInputTarget,
        channel: u64,
        content: String,
    ) -> BoxFuture<'a, Result<u64>>;
    fn start_agent_turn<'a>(
        &'a self,
        target: &'a RoutineInputTarget,
        request: RoutineTurnStartRequest,
    ) -> BoxFuture<'a, Result<RoutineTurnStartOutcome>>;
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
