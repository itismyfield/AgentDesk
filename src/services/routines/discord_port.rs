use std::sync::Arc;

use anyhow::{Result, anyhow};
use futures::future::BoxFuture;

use super::provider_choice::RunAi;
use super::store::RoutineStore;
use crate::domain::agent_handoff::InterruptPolicy;
use crate::domain::bot_role::UtilityBotRole;
use crate::domain::decision_options::Recipient;
use crate::domain::provider::ProviderKind;
use crate::services::agy_acp::recorded_steering::{Active, SteeringOffer};

pub type RoutineBotHttpResult = Result<RoutineInputTarget, (&'static str, String)>;
pub type OpenThread =
    dyn Fn(u64, String, bool, bool) -> BoxFuture<'static, Result<u64, (u16, String)>> + Send + Sync;
type ReadParent =
    dyn Fn(u64) -> BoxFuture<'static, Result<Option<u64>, (u16, String)>> + Send + Sync;
type ChannelCheck = dyn Fn(u64) -> BoxFuture<'static, Result<bool>> + Send + Sync;
type Steer =
    dyn Fn(u64, Arc<Active>, u64, String) -> BoxFuture<'static, SteeringOffer> + Send + Sync;
type PostNotice = dyn Fn(u64, RoutineNotice) -> BoxFuture<'static, Result<u64>> + Send + Sync;

pub struct RoutineInputTarget {
    pub steer: Option<Box<Steer>>,
    owner: Arc<dyn Send + Sync>,
    open: Box<OpenThread>,
    parent: Box<ReadParent>,
    pub set_archived: Box<dyn Fn(u64, bool) -> BoxFuture<'static, Result<bool>> + Send + Sync>,
    category: Box<ChannelCheck>,
    notice: Box<PostNotice>,
}

impl RoutineInputTarget {
    pub fn new(
        owner: Arc<dyn Send + Sync>,
        open: impl Fn(u64, String, bool, bool) -> BoxFuture<'static, Result<u64, (u16, String)>>
        + Send
        + Sync
        + 'static,
        parent: impl Fn(u64) -> BoxFuture<'static, Result<Option<u64>, (u16, String)>>
        + Send
        + Sync
        + 'static,
        set_archived: impl Fn(u64, bool) -> BoxFuture<'static, Result<bool>> + Send + Sync + 'static,
        category: impl Fn(u64) -> BoxFuture<'static, Result<bool>> + Send + Sync + 'static,
        notice: impl Fn(u64, RoutineNotice) -> BoxFuture<'static, Result<u64>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            steer: None,
            owner,
            open: Box::new(open),
            parent: Box::new(parent),
            set_archived: Box::new(set_archived),
            category: Box::new(category),
            notice: Box::new(notice),
        }
    }

    pub fn owns(&self, owner: Arc<dyn Send + Sync>) -> bool {
        Arc::ptr_eq(&self.owner, &owner)
    }

    pub async fn has_category(&self, channel: u64) -> Result<bool> {
        (self.category)(channel).await
    }

    pub async fn post_notice(&self, channel: u64, content: RoutineNotice) -> Result<u64> {
        (self.notice)(channel, content).await
    }

    pub async fn open_thread(&self, parent: u64, name: &str) -> Result<u64> {
        self.open_scoped_thread(parent, name, false).await
    }

    pub async fn open_scoped_thread(&self, parent: u64, name: &str, private: bool) -> Result<u64> {
        (self.open)(parent, name.to_owned(), private, true)
            .await
            .map_err(|(_, error)| anyhow!(error))
    }

    pub(super) async fn open_log_thread(&self, parent: u64, name: &str) -> Result<u64> {
        (self.open)(parent, name.to_owned(), false, false)
            .await
            .map_err(|(_, error)| anyhow!(error))
    }

    pub(super) async fn open_input_thread(
        &self,
        parent: u64,
        name: &str,
    ) -> Result<u64, (u16, String)> {
        (self.open)(parent, name.to_owned(), false, true).await
    }

    pub(crate) async fn read_parent(&self, thread: u64) -> Result<Option<u64>, (u16, String)> {
        (self.parent)(thread).await
    }
}

type InputLive = dyn Fn() -> BoxFuture<'static, Result<bool>> + Send + Sync;

enum InputClaim {
    Routine { store: RoutineStore, run_id: String },
    Custom(Box<InputLive>),
}

pub struct RoutineInputClaim(InputClaim);

impl RoutineInputClaim {
    pub fn new(
        live: impl Fn() -> BoxFuture<'static, Result<bool>> + Send + Sync + 'static,
    ) -> Self {
        Self(InputClaim::Custom(Box::new(live)))
    }

    pub fn routine(store: RoutineStore, run_id: String) -> Self {
        Self(InputClaim::Routine { store, run_id })
    }

    pub fn is_routine(&self) -> bool {
        matches!(self.0, InputClaim::Routine { .. })
    }

    pub async fn check(&self) -> Result<()> {
        let live = match &self.0 {
            InputClaim::Routine { store, run_id } => store.input_admission_live(run_id).await?,
            InputClaim::Custom(live) => live().await?,
        };
        anyhow::ensure!(live, "input claim is no longer live");
        Ok(())
    }

    pub async fn check_in_tx(&self, conn: &mut sqlx::PgConnection) -> Result<()> {
        if let InputClaim::Routine { run_id, .. } = &self.0 {
            anyhow::ensure!(
                RoutineStore::input_admission_live_on(conn, run_id).await?,
                "input claim is no longer live"
            );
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
    pub const SOURCE: &str = crate::domain::agent_handoff::ROUTINE_SOURCE;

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

pub struct RoutineCardNotice {
    pub pool: sqlx::PgPool,
    pub run_id: String,
    pub origin_id: String,
    pub agent_id: String,
    pub provider: String,
    pub parent: u64,
    pub name: String,
    pub description: Option<String>,
    pub task_detail: Option<String>,
    pub detection: Option<String>,
    pub started: i64,
    pub scheduled_for: Option<i64>,
}

pub enum RoutineNotice {
    Text(String),
    Detection(String),
    Card(RoutineCardNotice),
}

pub struct RoutineAiRequest<'a> {
    pub pool: &'a sqlx::PgPool,
    pub usual: &'a ProviderKind,
    pub channel: u64,
    pub parent: u64,
    pub agent: &'a str,
    pub text: &'a str,
    pub same_provider_only: bool,
}

pub async fn forward_receipt<T: serde::de::DeserializeOwned>(
    pool: &sqlx::PgPool,
    owner: &str,
    path: &str,
) -> Result<T> {
    use crate::services::session_forwarding::{
        ForwardCallerContext, ForwardResolution, resolve_forward_target, trusted_request,
    };
    let ctx = ForwardCallerContext::from_live_globals(Some(pool.clone()));
    let ForwardResolution::Forward(target) = resolve_forward_target(&ctx, Some(owner), pool).await
    else {
        anyhow::bail!("previous node unavailable")
    };
    let response = trusted_request(&ctx, &target, reqwest::Method::GET, path)
        .map_err(|_| anyhow!("receipt request unavailable"))?
        .send()
        .await?
        .error_for_status()?;
    Ok(response.json().await?)
}

pub trait RoutineBotHttpPort: Send + Sync {
    fn decision_recipient<'a>(
        &'a self,
        _provider: &'a str,
        _channel: u64,
        _recipient: &'a Recipient,
    ) -> BoxFuture<'a, Result<Recipient>> {
        Box::pin(async { anyhow::bail!("decision_bot_unavailable") })
    }

    fn choose_ai<'a>(&'a self, _request: RoutineAiRequest<'a>) -> BoxFuture<'a, Result<RunAi>> {
        Box::pin(async { anyhow::bail!("routine AI choice unavailable") })
    }

    fn official_ready(
        &self,
        _provider: &str,
        _parent: u64,
        _thread: u64,
    ) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn withdraw_input(&self, _thread: u64, _origin: String) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }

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

    fn drop_ended_runs<'a>(&'a self, _pool: &'a sqlx::PgPool) -> BoxFuture<'a, ()> {
        Box::pin(async {})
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
    fn resolve<'a>(&'a self, bot: &'a str, channel: u64) -> BoxFuture<'a, RoutineBotHttpResult>;
}

pub(super) struct RoutineThreadHttp {
    pub(super) target: RoutineInputTarget,
    pub(super) bot: String,
}

pub(super) async fn resolve_routine_thread_http(
    bot_http: &dyn RoutineBotHttpPort,
    provider_name: &str,
    agent_id: &str,
    channel: u64,
) -> Result<RoutineThreadHttp> {
    let mut errors = Vec::new();
    let mut tried = Vec::new();
    for bot in [provider_name, agent_id, UtilityBotRole::Notify.alias()] {
        if bot.trim().is_empty() || tried.contains(&bot) {
            continue;
        }
        tried.push(bot);
        match bot_http.resolve(bot, channel).await {
            Ok(target) => {
                return Ok(RoutineThreadHttp {
                    target,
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
