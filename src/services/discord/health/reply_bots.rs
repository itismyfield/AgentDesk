use super::{HealthRegistry, UtilityBotClient, serenity};
use crate::config::Config;
use futures::{StreamExt, stream::FuturesUnordered};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

impl HealthRegistry {
    pub(super) fn init_reply_bots(
        &self,
        config: &Config,
        by_token: &mut HashMap<String, Arc<UtilityBotClient>>,
    ) {
        let gateways = crate::services::discord::agentdesk_config::agent_bot_names(config);
        let clients: BTreeMap<_, _> = config
            .discord
            .bots
            .iter()
            .filter(|(name, slot)| {
                !slot.runs_provider()
                    && !gateways.contains(*name)
                    && crate::credential::is_valid_bot_name(name)
            })
            .filter_map(|(name, _)| {
                let token = crate::credential::read_bot_token(name)?;
                Some((name.clone(), UtilityBotClient::for_token(by_token, token)))
            })
            .collect();
        for binding in &config.remote_agents.bindings {
            let name = binding.reply_bot.as_deref().unwrap_or_default();
            let reason = match config.discord.bots.get(name) {
                _ if name.trim().is_empty() => "empty reply_bot",
                None => "reply_bot not defined in discord.bots",
                Some(slot) if slot.runs_provider() => "reply_bot must be a token-only slot",
                Some(_) if gateways.contains(name) => {
                    "reply_bot already assigned to an agent gateway"
                }
                Some(_) if !clients.contains_key(name) => "reply_bot credential file unavailable",
                Some(_) => continue,
            };
            tracing::warn!(
                channel = binding.channel_id,
                reason,
                "remote_agents binding disabled"
            );
        }
        let _ = self.reply_bots.set(clients);
    }

    pub(in crate::services::discord) async fn reply_bot_identity(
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

    pub(super) async fn original_reply_http(&self, user: u64) -> Option<Arc<serenity::Http>> {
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
}
