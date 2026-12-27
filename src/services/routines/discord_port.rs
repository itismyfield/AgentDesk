use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use futures::future::BoxFuture;
use poise::serenity_prelude::{AutoArchiveDuration, ChannelId, ChannelType, CreateThread, Http};

use super::store::RoutineStore;
use crate::domain::agent_handoff::InterruptPolicy;
use crate::domain::bot_role::UtilityBotRole;

pub type RoutineBotHttpResult = Result<Arc<Http>, (&'static str, String)>;

pub struct RoutineInputTarget {
    pub owner_http: Arc<Http>,
}

impl RoutineInputTarget {
    pub async fn open_thread(&self, parent: u64, name: &str) -> Result<u64> {
        self.open_scoped_thread(parent, name, false).await
    }

    pub async fn open_scoped_thread(&self, parent: u64, name: &str, private: bool) -> Result<u64> {
        let kind = if private {
            ChannelType::PrivateThread
        } else {
            ChannelType::PublicThread
        };
        let parent = ChannelId::new(parent);
        let new = CreateThread::new(name.chars().take(100).collect::<String>())
            .kind(kind)
            .auto_archive_duration(AutoArchiveDuration::OneDay);
        let created = parent.create_thread(&*self.owner_http, new);
        let thread = adk_runtime::services::discord_http::admitted(created).await?;
        if thread.parent_id != Some(parent) || thread.kind != kind || thread.id == parent {
            bail!("input thread does not match its parent and requested type");
        }
        crate::services::channel_roles::config_projection::remember_thread_parent(
            thread.id, parent,
        );
        Ok(thread.id.get())
    }
}

type InputLive = dyn Fn() -> BoxFuture<'static, Result<bool>> + Send + Sync;

pub struct RoutineInputClaim(Box<InputLive>);

impl RoutineInputClaim {
    pub fn new(
        live: impl Fn() -> BoxFuture<'static, Result<bool>> + Send + Sync + 'static,
    ) -> Self {
        Self(Box::new(live))
    }

    pub fn routine(store: RoutineStore, run_id: String) -> Self {
        Self::new(move || {
            let (store, run_id) = (store.clone(), run_id.clone());
            Box::pin(async move { store.input_admission_live(&run_id).await })
        })
    }

    pub async fn check(&self) -> Result<()> {
        if !(self.0)().await? {
            anyhow::bail!("input claim is no longer live");
        }
        Ok(())
    }
}

pub struct RoutineTurnStartRequest {
    pub admission: RoutineInputClaim,
    pub interrupt_policy: Option<InterruptPolicy>,
    pub provider: String,
    pub parent_channel_id: u64,
    pub channel_id: u64,
    pub prompt: String,
    pub origin_id: String,
}

impl RoutineTurnStartRequest {
    pub const SOURCE: &str = "routine-runtime";

    pub fn metadata(&self) -> serde_json::Value {
        let metadata = serde_json::json!({"human_input": {"origin_id": self.origin_id}});
        match self.interrupt_policy {
            Some(policy) => policy.place(Some(metadata)).expect("object metadata"),
            None => metadata,
        }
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

pub enum RoutineNotice {
    Text(String),
    Detection(String),
}

pub trait RoutineBotHttpPort: Send + Sync {
    fn previous_input<'a>(
        &'a self,
        pool: &'a sqlx::PgPool,
        provider: &'a str,
        channel_id: u64,
        origin: &'a str,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            use crate::services::agents::input_result::{OriginChannel, lookup};
            anyhow::ensure!(
                crate::config::runtime_root().is_some(),
                "runtime root unavailable"
            );
            let target = OriginChannel {
                provider: provider.into(),
                channel_id,
            };
            Ok(lookup(pool, "", origin, &[target])
                .await
                .map_err(anyhow::Error::msg)?
                .is_some())
        })
    }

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
        content: RoutineNotice,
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
