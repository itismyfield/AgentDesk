use super::*;

fn channel_map<T>(
    field: &serde_json::Value,
    parse: impl Fn(&serde_json::Value) -> Option<T>,
) -> std::collections::HashMap<String, T> {
    field
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(id, value)| Some((id.clone(), parse(value)?)))
        .collect()
}

async fn kv_meta_value(pool: &sqlx::PgPool, key: &str) -> Result<Option<String>, String> {
    sqlx::query_scalar::<_, String>("SELECT value FROM kv_meta WHERE key = $1 LIMIT 1")
        .bind(key)
        .fetch_optional(pool)
        .await
        .map_err(|error| format!("load kv_meta {key}: {error}"))
}

pub async fn load_last_session_path_async(
    pg_pool: Option<&sqlx::PgPool>,
    token_hash: &str,
    channel_id: u64,
    deadline: Option<std::time::Instant>,
) -> Option<String> {
    use crate::services::discord::{internal_api, session_locator::before_deadline};

    let key = last_session_path_key(token_hash, channel_id);
    let direct = internal_api::get_kv_value_async(None, &key);
    let value = match before_deadline(deadline, direct).await? {
        Ok(value) => value,
        Err(_) => before_deadline(deadline, kv_meta_value(pg_pool?, &key))
            .await?
            .ok()?,
    };
    value.filter(|path| !path.trim().is_empty())
}

pub fn load_bot_settings(token: &str) -> DiscordBotSettings {
    let (agent, provider, owner_user_id, auth) = agentdesk_config::find_discord_bot_by_token(token)
        .map(|bot| (bot.agent, bot.provider, bot.owner_id, bot.auth))
        .unwrap_or_default();
    let legacy = bot_settings_path()
        .and_then(|path| fs::read_to_string(path).ok())
        .and_then(|content| serde_json::from_str(&content).ok());
    let entry = legacy
        .as_ref()
        .and_then(|json| find_bot_settings_entry(json, token))
        .map(|(_, entry)| entry)
        .unwrap_or(&serde_json::Value::Null);
    let string = |value: &serde_json::Value| value.as_str().map(str::to_owned);
    let pending = |field: &str| {
        entry[field]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(string)
            .collect()
    };

    DiscordBotSettings {
        agent,
        provider: provider.unwrap_or(ProviderKind::Claude),
        allowed_tools: auth
            .allowed_tools
            .map(normalize_allowed_tools)
            .unwrap_or_else(|| {
                DEFAULT_ALLOWED_TOOLS
                    .iter()
                    .map(|tool| (*tool).to_string())
                    .collect()
            }),
        allowed_channel_ids: auth.allowed_channel_ids.unwrap_or_default(),
        require_mention_channel_ids: auth.require_mention_channel_ids.unwrap_or_default(),
        channel_model_overrides: channel_map(&entry["channel_model_overrides"], string),
        channel_fast_modes: channel_map(&entry["channel_fast_modes"], serde_json::Value::as_bool),
        channel_fast_mode_reset_pending: pending("channel_fast_mode_reset_pending"),
        channel_relaunch_pending: pending("channel_relaunch_pending"),
        channel_effort_levels: channel_map(&entry["channel_effort_levels"], string),
        owner_user_id,
        allowed_user_ids: auth.allowed_user_ids.unwrap_or_default(),
        allow_all_users: auth.allow_all_users.unwrap_or_default(),
        allowed_bot_ids: auth.allowed_bot_ids.unwrap_or_default(),
    }
}

pub fn load_discord_bot_launch_configs() -> Vec<DiscordBotLaunchConfig> {
    let Some(config) = agentdesk_config::load_agentdesk_config() else {
        return Vec::new();
    };
    let agent_bot_names = agentdesk_config::agent_bot_names(&config);
    let mut configs = agentdesk_config::resolve_discord_bot_configs(&config)
        .into_iter()
        .filter(|bot| agent_bot_names.contains(&bot.name))
        .map(|bot| DiscordBotLaunchConfig {
            hash_key: discord_token_hash(&bot.token),
            token: bot.token,
            provider: bot.provider.unwrap_or(ProviderKind::Claude),
        })
        .collect::<Vec<_>>();
    configs.sort_by(|left, right| left.hash_key.cmp(&right.hash_key));
    configs.dedup_by(|left, right| left.token == right.token);
    configs
}

pub fn resolve_discord_token_by_hash(hash: &str) -> Option<String> {
    agentdesk_config::load_discord_bot_configs()
        .into_iter()
        .find(|bot| discord_token_hash(&bot.token) == hash)
        .map(|bot| bot.token)
}

pub fn resolve_discord_bot_provider(token: &str) -> ProviderKind {
    load_bot_settings(token).provider
}
