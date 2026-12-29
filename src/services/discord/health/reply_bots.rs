use crate::config::Config;
use crate::services::discord::outbound::bot_http::{BotHandles, UtilityBotClient};
use std::collections::{BTreeMap, HashMap};

pub(in crate::services::discord) fn init_utility_bots(bots: &BotHandles) {
    let mut clients = HashMap::new();
    for runtime in &bots.utility_bots {
        let bot_name = runtime.role.alias();
        let Some(token) = crate::credential::read_utility_bot_token(runtime.role) else {
            continue;
        };
        *runtime.client() = UtilityBotClient::for_token(&mut clients, token);
        let ts = chrono::Local::now().format("%H:%M:%S");
        let emoji = runtime.role.log_emoji();
        tracing::info!("  [{ts}] {emoji} {bot_name} bot loaded for /api/discord/send routing");
    }
}

pub(in crate::services::discord) fn init_reply_bots(bots: &BotHandles, config: &Config) {
    bots.reply_bots.get_or_init(|| {
        let mut by_token = HashMap::new();
        for runtime in &bots.utility_bots {
            let client = runtime.client();
            if let Some(http) = &client.http {
                by_token.insert(http.token().to_owned(), client.clone());
            }
        }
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
                let client = UtilityBotClient::for_token(&mut by_token, token);
                Some((name.clone(), client))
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
            let channel_id = binding.channel_id;
            tracing::warn!(channel_id, reason, "remote_agents binding disabled");
        }
        clients
    });
}
