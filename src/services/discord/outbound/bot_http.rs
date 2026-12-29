use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};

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

pub use crate::services::discord::health::UtilityBotUserIdResolution;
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

use crate::services::discord::shared_state::Connection;
pub use crate::services::discord::shared_state::RuntimeHttpCache;

pub fn connection(ctx: serenity::Context) -> Connection {
    Connection {
        channels: (&ctx.cache).into(),
        client: Box::new(ctx),
    }
}

pub fn context(cache: &RuntimeHttpCache) -> Option<&serenity::Context> {
    cache.gateway.get()?.client.downcast_ref()
}

pub fn bot(cache: &RuntimeHttpCache) -> Option<Arc<serenity::http::Http>> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(http) = crate::services::discord::shared_state::test_rest::current() {
        return Some(http);
    }
    if let Some(ctx) = context(cache) {
        return Some(ctx.http.clone());
    }
    if let Some(token) = cache.cached_bot_token.get() {
        return Some(Arc::new(
            crate::services::discord::outbound::rest::build_serenity_http(token),
        ));
    }
    None
}

pub fn owner_bot(cache: &RuntimeHttpCache) -> Result<Arc<serenity::http::Http>, String> {
    bot(cache).ok_or_else(|| "channel owner Discord REST credentials unavailable".to_string())
}

use crate::services::discord::health::{HealthRegistry, reply_bots};

pub fn clients(registry: &HealthRegistry) -> &Arc<BotHandles> {
    registry
        .bots
        .clients
        .downcast_ref()
        .expect("bot client type differs from registry binding")
}

pub fn new_registry() -> HealthRegistry {
    use super::send_gate::{ManualOutboundOptions, send_manual_message};
    use crate::services::discord::{
        catch_up::RUNTIME_PORTS, shared_state::health_ports::RegistryPorts,
    };
    use crate::services::message_outbox::source_registry::SendCallerClass;
    HealthRegistry::with_ports(RegistryPorts {
        clients: Box::new(Arc::new(BotHandles::default())),
        runtime: RUNTIME_PORTS,
        init: |r| reply_bots::init_utility_bots(clients(r)),
        reply: |r, c| reply_bots::init_reply_bots(clients(r), c),
        identity: |r, role| Box::pin(clients(r).utility_bot_user_id_resolution(role)),
        routine: |r, bot| Box::pin(clients(r).routine_bot(bot)),
        channel: |r, bot| {
            Box::pin(async move {
                let http = clients(r)
                    .resolve_bot_http(bot)
                    .await
                    .map_err(|(_, body)| body)?;
                Ok((&http).into())
            })
        },
        delete: |r, bot, c, m| {
            Box::pin(async move {
                let http = clients(r)
                    .resolve_bot_http(bot)
                    .await
                    .map_err(|(_, body)| body)?;
                super::super::http::delete_channel_message(&http, c, m)
                    .await
                    .map_err(|error| error.to_string())
            })
        },
        handoff: |r, pool, text, id, actor| {
            Box::pin(send_manual_message(
                r,
                Some(pool),
                text,
                (None, id),
                ManualOutboundOptions {
                    command_audit_actor: Some(actor),
                    ..Default::default()
                },
                SendCallerClass::LoopbackInternal,
            ))
        },
    })
}
