use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};

use crate::services::discord::SharedData;
#[cfg(windows)]
use crate::services::discord::shared_state::PortFuture;
use futures::{StreamExt, stream::FuturesUnordered};
use poise::serenity_prelude::{self as serenity, Http};

use crate::domain::bot_role::UtilityBotRole;
use crate::domain::provider::ProviderKind;

pub struct BotHandles {
    discord_http: tokio::sync::Mutex<Vec<(String, Arc<Http>)>>,
    pub utility_bots: [UtilityBotRuntime; UtilityBotRole::ALL.len()],
    pub reply_bots: OnceLock<BTreeMap<String, Arc<UtilityBotClient>>>,
}

impl Default for BotHandles {
    fn default() -> Self {
        Self {
            discord_http: Default::default(),
            utility_bots: UtilityBotRole::ALL.map(UtilityBotRuntime::new),
            reply_bots: Default::default(),
        }
    }
}

pub struct UtilityBotRuntime {
    pub role: UtilityBotRole,
    client: std::sync::Mutex<Arc<UtilityBotClient>>,
}

#[derive(Default)]
pub struct UtilityBotClient {
    pub http: Option<Arc<Http>>,
    pub user_id: tokio::sync::OnceCell<u64>,
}

impl UtilityBotClient {
    pub fn with_http(http: Arc<Http>) -> Arc<Self> {
        Arc::new(Self {
            http: Some(http),
            ..Default::default()
        })
    }

    pub fn for_token(clients: &mut HashMap<String, Arc<Self>>, token: String) -> Arc<Self> {
        clients
            .entry(format!("Bot {token}"))
            .or_insert_with_key(|token| {
                let http = crate::services::discord::outbound::rest::build_serenity_http(token);
                Self::with_http(Arc::new(http))
            })
            .clone()
    }

    pub async fn resolve_id(&self) -> UtilityBotUserIdResolution {
        match self
            .user_id
            .get_or_try_init(|| async {
                let http = self
                    .http
                    .as_ref()
                    .ok_or(UtilityBotUserIdResolution::Unconfigured)?;
                adk_runtime::services::discord_http::admitted(http.get_current_user())
                    .await
                    .map(|user| user.id.get())
                    .map_err(|_| UtilityBotUserIdResolution::Unavailable)
            })
            .await
        {
            Ok(id) => UtilityBotUserIdResolution::Resolved(*id),
            Err(reason) => reason,
        }
    }
}

impl UtilityBotRuntime {
    pub fn client(&self) -> std::sync::MutexGuard<'_, Arc<UtilityBotClient>> {
        self.client
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn new(role: UtilityBotRole) -> Self {
        Self {
            role,
            client: Default::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UtilityBotUserIdResolution {
    Resolved(u64),
    Unconfigured,
    Unavailable,
}

impl UtilityBotUserIdResolution {
    pub fn user_id(self) -> Option<u64> {
        match self {
            Self::Resolved(user_id) => Some(user_id),
            Self::Unconfigured | Self::Unavailable => None,
        }
    }
}

impl BotHandles {
    pub async fn register_http(&self, provider: String, http: Arc<Http>) {
        self.discord_http.lock().await.push((provider, http));
    }

    pub fn utility_bot(&self, role: UtilityBotRole) -> &UtilityBotRuntime {
        &self.utility_bots[role as usize]
    }

    pub async fn utility_bot_user_id_resolution(
        &self,
        role: UtilityBotRole,
    ) -> UtilityBotUserIdResolution {
        let client = self.utility_bot(role).client().clone();
        client.resolve_id().await
    }

    pub async fn provider_bot_http(&self, bot: &str) -> Option<Arc<Http>> {
        let clients = self.discord_http.lock().await;
        for (name, http) in clients.iter() {
            if bot_names_match(name, bot) {
                return Some(http.clone());
            }
        }
        None
    }

    pub async fn reply_bot_identity(
        &self,
        name: Option<&str>,
    ) -> Result<Option<u64>, &'static str> {
        let Some(client) = name.and_then(|name| self.reply_bots.get()?.get(name)) else {
            return Ok(None);
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), client.resolve_id())
            .await
            .ok()
            .and_then(|resolved| resolved.user_id())
            .map(Some)
            .ok_or("remote mailbox reply bot identity unavailable")
    }

    pub async fn original_reply_http(&self, user: u64) -> Option<Arc<Http>> {
        let clients = self.reply_bots.get()?;
        if let Some(client) = clients
            .values()
            .find(|client| client.user_id.get() == Some(&user))
        {
            return client.http.clone();
        }
        let mut candidates: FuturesUnordered<_> = clients
            .values()
            .map(|client| async move { (client.resolve_id().await.user_id(), &client.http) })
            .collect();
        while let Some((id, http)) = candidates.next().await {
            if id == Some(user) {
                return http.clone();
            }
        }
        None
    }
    pub async fn resolve_bot_http(&self, bot: &str) -> Result<Arc<Http>, (&'static str, String)> {
        if let Some(role) = UtilityBotRole::from_alias(bot) {
            return self.resolve_utility_bot_http(role);
        }

        self.provider_bot_http(bot).await.ok_or_else(|| {
            (
                "400 Bad Request",
                [r#"{"ok":false,"error":"unknown bot: "#, bot, r#""}"#].concat(),
            )
        })
    }

    pub fn resolve_utility_bot_http(
        &self,
        role: UtilityBotRole,
    ) -> Result<Arc<Http>, (&'static str, String)> {
        self.utility_bot(role).client().http.clone().ok_or_else(|| {
            (
                "503 Service Unavailable",
                [
                    r#"{"ok":false,"error":""#,
                    role.alias(),
                    " bot not configured (missing ",
                    role.credential_label(),
                    r#")"}"#,
                ]
                .concat(),
            )
        })
    }
}

fn bot_names_match(registered: &str, requested: &str) -> bool {
    let registered = registered.trim();
    let requested = requested.trim();
    if registered == requested || registered.eq_ignore_ascii_case(requested) {
        return true;
    }

    match (
        ProviderKind::from_str(registered),
        ProviderKind::from_str(requested),
    ) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

pub struct RuntimeHttpCache {
    pub cached_serenity_ctx: tokio::sync::OnceCell<serenity::Context>,
    pub cached_bot_token: tokio::sync::OnceCell<String>,
}

impl SharedData {
    pub fn provider_http(&self, ctx: &serenity::Context) -> Arc<serenity::Http> {
        self.serenity_http_or_token_fallback()
            .unwrap_or_else(|| ctx.http.clone())
    }

    pub fn serenity_http_or_token_fallback(&self) -> Option<Arc<serenity::http::Http>> {
        self.http.bot()
    }
}

impl RuntimeHttpCache {
    pub fn bot(&self) -> Option<Arc<serenity::http::Http>> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(http) = crate::services::discord::shared_state::test_rest::current() {
            return Some(http);
        }
        if let Some(ctx) = self.cached_serenity_ctx.get() {
            return Some(ctx.http.clone());
        }
        if let Some(token) = self.cached_bot_token.get() {
            return Some(Arc::new(
                crate::services::discord::outbound::rest::build_serenity_http(token),
            ));
        }
        None
    }

    pub fn owner_bot(&self) -> Result<Arc<serenity::http::Http>, String> {
        self.bot()
            .ok_or_else(|| "channel owner Discord REST credentials unavailable".to_string())
    }
}

#[derive(Clone, Copy)]
pub struct IdleClear<'a>(
    pub &'a Arc<poise::serenity_prelude::Http>,
    pub &'a Arc<SharedData>,
);

#[cfg(unix)]
impl IdleClear<'_> {
    pub async fn run(
        self,
        channels: &[u64],
        actor: &str,
    ) -> crate::services::discord::native_owners::IdleResult {
        let owners = self.1.restart.native_channel_owners.get().ok_or(false)?;
        (owners.clear_ports().ok_or(false)?.idle)(self.0, self.1, channels, actor).await
    }
}

#[cfg(windows)]
type IdleResult = Result<
    Vec<Option<crate::services::turn_orchestrator::native_settlement::ClearHostTarget>>,
    bool,
>;

#[cfg(windows)]
pub struct WindowsRelay {
    pub ready: for<'a> fn(&'a str) -> PortFuture<'a, bool>,
    pub idle: for<'a> fn(IdleClear<'a>, &'a [u64], &'a str) -> PortFuture<'a, IdleResult>,
}

#[cfg(windows)]
pub static WINDOWS_RELAY: std::sync::OnceLock<WindowsRelay> = std::sync::OnceLock::new();

#[cfg(windows)]
impl IdleClear<'_> {
    pub async fn run(self, channels: &[u64], actor: &str) -> IdleResult {
        (WINDOWS_RELAY.get().ok_or(false)?.idle)(self, channels, actor).await
    }
}
