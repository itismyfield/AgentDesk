use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};

use futures::{StreamExt, stream::FuturesUnordered};
use poise::serenity_prelude::{self as serenity, Http};

use crate::domain::bot_role::UtilityBotRole;
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;

pub type ApiSlots = dashmap::DashMap<ChannelId, tokio::time::Instant>;

pub type Handoff = dyn Fn(String, String) -> futures::future::BoxFuture<'static, Result<bool, &'static str>>
    + Send
    + Sync;

pub struct BotHandles {
    pub handoff: tokio::sync::watch::Sender<Option<std::sync::Weak<Handoff>>>,
    pub(in crate::services::chat) api_timestamps: Arc<ApiSlots>,
    discord_http: tokio::sync::Mutex<Vec<(String, Arc<Http>)>>,
    pub utility_bots: [UtilityBotRuntime; UtilityBotRole::ALL.len()],
    pub reply_bots: OnceLock<BTreeMap<String, Arc<UtilityBotClient>>>,
}

impl BotHandles {
    pub fn api_slots(&self) -> Arc<ApiSlots> {
        self.api_timestamps.clone()
    }
}

impl Default for BotHandles {
    fn default() -> Self {
        Self {
            api_timestamps: Default::default(),
            handoff: tokio::sync::watch::Sender::new(None),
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
    display_name: std::sync::OnceLock<String>,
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
                let http = crate::services::chat::outbound::rest::build_serenity_http(token);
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
                    .map(|user| {
                        let label = user.global_name.as_deref().unwrap_or(&user.name);
                        let _ = self.display_name.set(label.to_owned());
                        user.id.get()
                    })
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

pub use crate::services::chat::status::UtilityBotUserIdResolution;
impl BotHandles {
    #[cfg(any(test, feature = "test-support"))]
    pub async fn set_utility_bot_http_for_tests(&self, role: UtilityBotRole, http: Arc<Http>) {
        *self.utility_bot(role).client() = UtilityBotClient::with_http(http);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn set_utility_bot_user_id_for_tests(&self, role: UtilityBotRole, id: u64) {
        let client = self.utility_bot(role).client().clone();
        assert!(client.user_id.set(id).is_ok());
    }

    pub(in crate::services::chat) fn handoff_handler(&self) -> Option<Arc<Handoff>> {
        self.handoff.borrow().as_ref()?.upgrade()
    }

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

    pub fn reply_bot_display_name(&self, name: Option<&str>) -> Option<&str> {
        self.reply_bots
            .get()?
            .get(name?)?
            .display_name
            .get()
            .map(String::as_str)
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

pub(in crate::services::chat) fn bot_names_match(registered: &str, requested: &str) -> bool {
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

use crate::services::chat::ids::{self, channel_info};
pub use crate::services::chat::shared_state::RuntimeHttpCache;
use crate::services::chat::shared_state::{ChannelCache, Connection};

#[cfg(any(test, feature = "test-support"))]
pub fn test_outbound(http: Arc<Http>) -> Arc<dyn crate::domain::outbound::OutboundDelivery> {
    Arc::new(super::SerenityOutboundClient::new(http, Arc::default()))
}

pub(crate) fn channel_cache(cache: &Arc<serenity::Cache>) -> ChannelCache {
    let (category, cache) = (cache.clone(), cache.clone());
    ChannelCache {
        category: Arc::new(move |guild, parent| {
            let guild = category.guild(serenity::GuildId::new(guild))?;
            guild
                .channels
                .get(&ids::sdk_channel(parent))
                .map(|c| c.name.clone())
        }),
        info: Arc::new(move |id| {
            let id = ids::sdk_channel(id);
            cache.guilds().into_iter().find_map(|guild| {
                let guild = cache.guild(guild)?;
                let thread = || guild.threads.iter().find(|t| t.id == id);
                guild.channels.get(&id).or_else(thread).map(channel_info)
            })
        }),
    }
}

pub fn connection(ctx: serenity::Context) -> Connection {
    Connection {
        channels: channel_cache(&ctx.cache),
        #[cfg(any(test, feature = "test-support"))]
        reactions: test_outbound(ctx.http.clone()),
        client: Box::new(ctx),
    }
}

pub fn context(cache: &RuntimeHttpCache) -> Option<&serenity::Context> {
    cache.gateway.get()?.client.downcast_ref()
}

pub fn bot(cache: &RuntimeHttpCache) -> Option<Arc<serenity::http::Http>> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(http) = crate::services::chat::state::test_rest::current() {
        return Some(http);
    }
    if let Some(ctx) = context(cache) {
        return Some(ctx.http.clone());
    }
    if let Some(token) = cache.cached_bot_token.get() {
        return Some(Arc::new(
            crate::services::chat::outbound::rest::build_serenity_http(token),
        ));
    }
    None
}

pub fn owner_bot(cache: &RuntimeHttpCache) -> Result<Arc<serenity::http::Http>, String> {
    bot(cache).ok_or_else(|| "channel owner Discord REST credentials unavailable".to_string())
}

pub fn provider_http(cache: &RuntimeHttpCache, ctx: &serenity::Context) -> Arc<Http> {
    bot(cache).unwrap_or_else(|| ctx.http.clone())
}
use crate::services::chat::status::HealthRegistry;

pub fn clients(registry: &HealthRegistry) -> &Arc<BotHandles> {
    registry
        .bots
        .clients
        .downcast_ref()
        .expect("bot client type differs from registry binding") // agentdesk-audit: allow-unwrap — outbound::registry::new_registry is the sole constructor and always boxes Arc<BotHandles>
}
