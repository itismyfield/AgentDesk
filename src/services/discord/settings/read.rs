use super::*;
use crate::utils::discord::discord_token_hash;

#[derive(Clone, Debug, Default)]
struct LegacyBotSettingsEntry {
    channel_model_overrides: std::collections::HashMap<String, String>,
    channel_fast_modes: std::collections::HashMap<String, bool>,
    channel_fast_mode_reset_pending: std::collections::HashSet<String>,
    channel_relaunch_pending: std::collections::HashSet<String>,
    channel_effort_levels: std::collections::HashMap<String, String>,
}

type LegacyBotSettingsJson = serde_json::Map<String, serde_json::Value>;

fn read_legacy_bot_settings_json() -> anyhow::Result<Option<LegacyBotSettingsJson>> {
    let Some(path) = bot_settings_path() else {
        return Ok(None);
    };
    match fs::read_to_string(path) {
        Ok(content) => Ok(Some(serde_json::from_str(&content)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn legacy_bot_settings_entry(
    json: Option<&LegacyBotSettingsJson>,
    token: &str,
) -> LegacyBotSettingsEntry {
    let Some((_, entry)) = json.and_then(|obj| find_bot_settings_entry(obj, token)) else {
        return LegacyBotSettingsEntry::default();
    };

    let channel_model_overrides = entry
        .get("channel_model_overrides")
        .and_then(|v| v.as_object())
        .map(|obj| {
            obj.iter()
                .filter_map(|(channel_id, model)| {
                    model
                        .as_str()
                        .map(|model| (channel_id.clone(), model.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    let channel_fast_modes = entry
        .get("channel_fast_modes")
        .and_then(|v| v.as_object())
        .map(|obj| {
            obj.iter()
                .filter_map(|(channel_id, enabled)| {
                    enabled
                        .as_bool()
                        .map(|enabled| (channel_id.clone(), enabled))
                })
                .collect()
        })
        .unwrap_or_default();
    let channel_fast_mode_reset_pending = entry
        .get("channel_fast_mode_reset_pending")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|channel_id| channel_id.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default();
    let channel_relaunch_pending = entry
        .get("channel_relaunch_pending")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|id| id.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let channel_effort_levels = entry
        .get("channel_effort_levels")
        .and_then(|v| v.as_object())
        .map(|obj| {
            let levels = obj
                .iter()
                .filter_map(|(id, level)| Some((id, level.as_str()?)));
            levels
                .map(|(id, level)| (id.clone(), level.to_string()))
                .collect()
        })
        .unwrap_or_default();

    LegacyBotSettingsEntry {
        channel_model_overrides,
        channel_fast_modes,
        channel_fast_mode_reset_pending,
        channel_relaunch_pending,
        channel_effort_levels,
    }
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
    let configured = agentdesk_config::find_discord_bot_by_token(token);
    let legacy = read_legacy_bot_settings_json().ok().flatten();
    bot_settings_from_entries(
        configured.as_ref(),
        legacy_bot_settings_entry(legacy.as_ref(), token),
    )
}

fn bot_settings_from_entries(
    configured: Option<&agentdesk_config::ResolvedDiscordBotConfig>,
    legacy: LegacyBotSettingsEntry,
) -> DiscordBotSettings {
    let provider =
        (configured.and_then(|bot| bot.provider.clone())).unwrap_or(ProviderKind::Claude);
    let allowed_tools = configured
        .and_then(|bot| bot.auth.allowed_tools.as_ref().cloned())
        .map(|tools| normalize_allowed_tools(&tools))
        .unwrap_or_else(|| {
            DEFAULT_ALLOWED_TOOLS
                .iter()
                .map(|tool| (*tool).to_string())
                .collect()
        });

    DiscordBotSettings {
        agent: configured.and_then(|bot| bot.agent.clone()),
        provider,
        allowed_tools,
        allowed_channel_ids: Option::unwrap_or_default(
            configured.and_then(|bot| bot.auth.allowed_channel_ids.clone()),
        ),
        require_mention_channel_ids: Option::unwrap_or_default(
            configured.and_then(|bot| bot.auth.require_mention_channel_ids.clone()),
        ),
        channel_model_overrides: legacy.channel_model_overrides,
        channel_fast_modes: legacy.channel_fast_modes,
        channel_fast_mode_reset_pending: legacy.channel_fast_mode_reset_pending,
        channel_relaunch_pending: legacy.channel_relaunch_pending,
        channel_effort_levels: legacy.channel_effort_levels,
        owner_user_id: configured.and_then(|bot| bot.owner_id),
        allowed_user_ids: Option::unwrap_or_default(
            configured.and_then(|bot| bot.auth.allowed_user_ids.clone()),
        ),
        allow_all_users: configured.is_some_and(|bot| bot.auth.allow_all_users == Some(true)),
        allowed_bot_ids: Option::unwrap_or_default(
            configured.and_then(|bot| bot.auth.allowed_bot_ids.clone()),
        ),
    }
}

pub fn load_discord_bot_launch_configs() -> Vec<DiscordBotLaunchConfig> {
    let config = agentdesk_config::load_agentdesk_config();
    let (configured, agent_bot_names) = bot_launch_inputs(config.as_ref());
    bot_launch_configs(&configured, &agent_bot_names)
}

fn bot_launch_inputs(
    config: Option<&crate::config::Config>,
) -> (
    Vec<agentdesk_config::ResolvedDiscordBotConfig>,
    std::collections::HashSet<String>,
) {
    let Some(config) = config else {
        return Default::default();
    };
    let names = agentdesk_config::agent_bot_names(config);
    (agentdesk_config::resolve_discord_bot_configs(config), names)
}

fn bot_launch_configs(
    configured: &[agentdesk_config::ResolvedDiscordBotConfig],
    agent_bot_names: &std::collections::HashSet<String>,
) -> Vec<DiscordBotLaunchConfig> {
    if !configured.is_empty() {
        let mut configs = configured
            .iter()
            .filter(|bot| agent_bot_names.contains(&bot.name))
            .map(|bot| {
                let provider = bot.provider.clone().unwrap_or(ProviderKind::Claude);
                DiscordBotLaunchConfig {
                    hash_key: discord_token_hash(&bot.token),
                    token: bot.token.clone(),
                    provider,
                }
            })
            .collect::<Vec<_>>();
        configs.sort_by(|left, right| left.hash_key.cmp(&right.hash_key));
        configs.dedup_by(|left, right| left.token == right.token);
        return configs;
    }

    Vec::new()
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
