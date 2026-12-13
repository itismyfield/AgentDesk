use super::*;
use crate::utils::discord::discord_token_hash;

#[derive(Clone, Debug, Default)]
struct LegacyBotSettingsEntry {
    agent: Option<String>,
    provider: Option<ProviderKind>,
    allowed_tools: Option<Vec<String>>,
    allowed_channel_ids: Vec<u64>,
    require_mention_channel_ids: Vec<u64>,
    channel_model_overrides: std::collections::HashMap<String, String>,
    channel_fast_modes: std::collections::HashMap<String, bool>,
    channel_fast_mode_reset_pending: std::collections::HashSet<String>,
    channel_codex_goals: std::collections::HashMap<String, bool>,
    channel_codex_goals_reset_pending: std::collections::HashSet<String>,
    channel_relaunch_pending: std::collections::HashSet<String>,
    channel_effort_levels: std::collections::HashMap<String, String>,
    channel_node_overrides: std::collections::HashMap<String, String>,
    owner_user_id: Option<u64>,
    allowed_user_ids: Vec<u64>,
    allow_all_users: Option<bool>,
    allowed_bot_ids: Vec<u64>,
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

    let agent = entry
        .get("agent")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);
    let provider = entry
        .get("provider")
        .and_then(|v| v.as_str())
        .map(ProviderKind::from_str_or_unsupported);
    let allowed_channel_ids = entry
        .get("allowed_channel_ids")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(json_u64).collect())
        .unwrap_or_default();
    let require_mention_channel_ids = entry
        .get("require_mention_channel_ids")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(json_u64).collect())
        .unwrap_or_default();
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
    let channel_codex_goals = entry
        .get("channel_codex_goals")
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
    let channel_codex_goals_reset_pending = entry
        .get("channel_codex_goals_reset_pending")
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
    let channel_node_overrides = entry
        .get("channel_node_overrides")
        .and_then(|v| v.as_object())
        .map(|obj| {
            obj.iter()
                .filter_map(|(channel_id, instance_id)| {
                    instance_id
                        .as_str()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(|value| (channel_id.clone(), value.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    let owner_user_id = entry.get("owner_user_id").and_then(json_u64);
    let allowed_user_ids = entry
        .get("allowed_user_ids")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(json_u64).collect())
        .unwrap_or_default();
    let allow_all_users = entry.get("allow_all_users").and_then(|v| v.as_bool());
    let allowed_bot_ids = entry
        .get("allowed_bot_ids")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(json_u64).collect())
        .unwrap_or_default();

    let allowed_tools = match entry.get("allowed_tools") {
        None => None,
        Some(value) => value
            .as_array()
            .map(|tools_arr| normalize_allowed_tools(tools_arr.iter().filter_map(|v| v.as_str()))),
    };

    LegacyBotSettingsEntry {
        agent,
        provider,
        allowed_tools,
        allowed_channel_ids,
        require_mention_channel_ids,
        channel_model_overrides,
        channel_fast_modes,
        channel_fast_mode_reset_pending,
        channel_codex_goals,
        channel_codex_goals_reset_pending,
        channel_relaunch_pending,
        channel_effort_levels,
        channel_node_overrides,
        owner_user_id,
        allowed_user_ids,
        allow_all_users,
        allowed_bot_ids,
    }
}

fn warn_legacy_bot_setting_fallback(field_name: &str) {
    tracing::warn!(
        field = %field_name,
        "bot setting missing from YAML, falling back to legacy bot_settings.json"
    );
}

fn fallback_legacy_option<T>(
    configured: Option<T>,
    legacy: Option<T>,
    field_name: &'static str,
) -> Option<T> {
    configured.or_else(|| {
        legacy.map(|value| {
            warn_legacy_bot_setting_fallback(field_name);
            value
        })
    })
}

fn fallback_legacy_vec<T>(
    configured: Option<Vec<T>>,
    legacy: Vec<T>,
    field_name: &'static str,
) -> Vec<T> {
    match configured {
        Some(values) => values,
        None if !legacy.is_empty() => {
            warn_legacy_bot_setting_fallback(field_name);
            legacy
        }
        None => Vec::new(),
    }
}

async fn kv_meta_value(pool: &sqlx::PgPool, key: &str) -> Result<Option<String>, String> {
    sqlx::query_scalar::<_, String>("SELECT value FROM kv_meta WHERE key = $1 LIMIT 1")
        .bind(key)
        .fetch_optional(pool)
        .await
        .map_err(|error| format!("load kv_meta {key}: {error}"))
}

fn load_kv_meta_value_pg(pg_pool: Option<&sqlx::PgPool>, key: &str) -> Option<String> {
    let pg_pool = pg_pool?;
    let key = key.to_string();
    crate::utils::async_bridge::block_on_pg_result(
        pg_pool,
        move |pool| async move { kv_meta_value(&pool, &key).await },
        |message| message,
    )
    .ok()
    .flatten()
    .filter(|value| !value.trim().is_empty())
}

fn load_kv_meta_value(pg_pool: Option<&sqlx::PgPool>, key: &str) -> Option<String> {
    if let Ok(value) = crate::services::discord::internal_api::get_kv_value(key) {
        return value.filter(|value| !value.trim().is_empty());
    }

    load_kv_meta_value_pg(pg_pool, key)
}

pub fn load_last_session_path(
    pg_pool: Option<&sqlx::PgPool>,
    token_hash: &str,
    channel_id: u64,
) -> Option<String> {
    load_kv_meta_value(pg_pool, &last_session_path_key(token_hash, channel_id))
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
    let provider = fallback_legacy_option(
        configured.and_then(|bot| bot.provider.clone()),
        legacy.provider.clone(),
        "provider",
    )
    .unwrap_or(ProviderKind::Claude);
    let allowed_tools = configured
        .and_then(|bot| bot.auth.allowed_tools.as_ref().cloned())
        .map(|tools| normalize_allowed_tools(&tools))
        .or(legacy.allowed_tools.clone())
        .unwrap_or_else(|| {
            DEFAULT_ALLOWED_TOOLS
                .iter()
                .map(|tool| (*tool).to_string())
                .collect()
        });

    DiscordBotSettings {
        agent: fallback_legacy_option(
            configured.and_then(|bot| bot.agent.clone()),
            legacy.agent,
            "agent",
        ),
        provider,
        allowed_tools,
        allowed_channel_ids: fallback_legacy_vec(
            configured.and_then(|bot| bot.auth.allowed_channel_ids.clone()),
            legacy.allowed_channel_ids,
            "allowed_channel_ids",
        ),
        require_mention_channel_ids: fallback_legacy_vec(
            configured.and_then(|bot| bot.auth.require_mention_channel_ids.clone()),
            legacy.require_mention_channel_ids,
            "require_mention_channel_ids",
        ),
        channel_model_overrides: legacy.channel_model_overrides,
        channel_fast_modes: legacy.channel_fast_modes,
        channel_fast_mode_reset_pending: legacy.channel_fast_mode_reset_pending,
        channel_codex_goals: legacy.channel_codex_goals,
        channel_codex_goals_reset_pending: legacy.channel_codex_goals_reset_pending,
        channel_relaunch_pending: legacy.channel_relaunch_pending,
        channel_effort_levels: legacy.channel_effort_levels,
        channel_node_overrides: legacy.channel_node_overrides,
        owner_user_id: fallback_legacy_option(
            configured.and_then(|bot| bot.owner_id),
            legacy.owner_user_id,
            "owner_user_id",
        ),
        allowed_user_ids: fallback_legacy_vec(
            configured.and_then(|bot| bot.auth.allowed_user_ids.clone()),
            legacy.allowed_user_ids,
            "allowed_user_ids",
        ),
        allow_all_users: fallback_legacy_option(
            configured.and_then(|bot| bot.auth.allow_all_users),
            legacy.allow_all_users,
            "allow_all_users",
        )
        .unwrap_or(false),
        allowed_bot_ids: fallback_legacy_vec(
            configured.and_then(|bot| bot.auth.allowed_bot_ids.clone()),
            legacy.allowed_bot_ids,
            "allowed_bot_ids",
        ),
    }
}

pub fn load_discord_bot_launch_configs() -> Vec<DiscordBotLaunchConfig> {
    let config = agentdesk_config::load_agentdesk_config();
    let (configured, agent_bot_names) = bot_launch_inputs(config.as_ref());
    let legacy = read_legacy_bot_settings_json().ok().flatten();
    bot_launch_configs(&configured, &agent_bot_names, legacy.as_ref())
}

/// Returns the token hashes of a complete, nonempty set of channel delivery candidates.
pub fn confirmed_restart_report_candidates(
    provider: &ProviderKind,
    channel_id: ChannelId,
    channel_name: Option<&str>,
) -> Option<Vec<String>> {
    let config = crate::config::runtime_config_optional();
    let (configured, agent_bot_names) = bot_launch_inputs(config.as_ref());
    if config.as_ref().is_some_and(|config| {
        config.discord.bots.iter().any(|(name, bot)| {
            agent_bot_names.contains(name)
                && !configured.iter().any(|resolved| &resolved.name == name)
                && (configured.is_empty()
                    || bot
                        .provider
                        .as_deref()
                        .and_then(ProviderKind::from_str)
                        .is_none_or(|configured_provider| &configured_provider == provider))
        })
    }) {
        return None;
    }
    let legacy = read_legacy_bot_settings_json().ok()?;
    if configured.is_empty()
        && legacy
            .as_ref()
            .is_some_and(legacy_has_unavailable_bot_token)
    {
        return None;
    }
    let mut candidates = Vec::new();
    for launch in bot_launch_configs(&configured, &agent_bot_names, legacy.as_ref()) {
        if &launch.provider != provider {
            continue;
        }
        let configured_bot = configured.iter().find(|bot| bot.token == launch.token);
        let settings = bot_settings_from_entries(
            configured_bot,
            legacy_bot_settings_entry(legacy.as_ref(), &launch.token),
        );
        if validate_bot_channel_routing(&settings, provider, channel_id, channel_name, false)
            .is_ok()
        {
            candidates.push(discord_token_hash(&launch.token));
        }
    }
    (!candidates.is_empty()).then_some(candidates)
}

fn legacy_has_unavailable_bot_token(entries: &LegacyBotSettingsJson) -> bool {
    entries.iter().any(|(key, entry)| {
        if key == "suffix_map" {
            return false;
        }
        match entry.get("token") {
            Some(token) => token.as_str().is_none_or(|value| value.trim().is_empty()),
            // Runtime-only rows share bot keys but carry no launch or authorization fields.
            None => [
                "provider",
                "agent",
                "allowed_tools",
                "allowed_channel_ids",
                "require_mention_channel_ids",
                "owner_user_id",
                "allowed_user_ids",
                "allow_all_users",
                "allowed_bot_ids",
            ]
            .into_iter()
            .any(|field| entry.get(field).is_some()),
        }
    })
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
    legacy: Option<&LegacyBotSettingsJson>,
) -> Vec<DiscordBotLaunchConfig> {
    if !configured.is_empty() {
        let mut configs = configured
            .iter()
            .filter(|bot| agent_bot_names.contains(&bot.name))
            .map(|bot| {
                let legacy_settings = legacy_bot_settings_entry(legacy, &bot.token);
                DiscordBotLaunchConfig {
                    hash_key: discord_token_hash(&bot.token),
                    token: bot.token.clone(),
                    provider: bot
                        .provider
                        .clone()
                        .or(legacy_settings.provider)
                        .unwrap_or(ProviderKind::Claude),
                }
            })
            .collect::<Vec<_>>();
        configs.sort_by(|left, right| left.hash_key.cmp(&right.hash_key));
        configs.dedup_by(|left, right| left.token == right.token);
        return configs;
    }

    let Some(obj) = legacy else {
        return Vec::new();
    };

    let mut configs_by_token: std::collections::BTreeMap<String, DiscordBotLaunchConfig> =
        std::collections::BTreeMap::new();
    for (hash_key, entry) in obj {
        let Some(token) = entry.get("token").and_then(|v| v.as_str()) else {
            continue;
        };
        let provider = entry
            .get("provider")
            .and_then(|v| v.as_str())
            .map(ProviderKind::from_str_or_unsupported)
            .unwrap_or(ProviderKind::Claude);
        let config = DiscordBotLaunchConfig {
            hash_key: hash_key.clone(),
            token: token.to_string(),
            provider,
        };
        let canonical_key = discord_token_hash(token);
        match configs_by_token.get(token) {
            Some(existing) if existing.hash_key == canonical_key => {}
            _ if hash_key == &canonical_key => {
                configs_by_token.insert(token.to_string(), config);
            }
            None => {
                configs_by_token.insert(token.to_string(), config);
            }
            Some(_) => {}
        }
    }
    configs_by_token.into_values().collect()
}

pub fn resolve_discord_token_by_hash(hash: &str) -> Option<String> {
    if let Some(token) = agentdesk_config::load_discord_bot_configs()
        .into_iter()
        .find(|bot| discord_token_hash(&bot.token) == hash)
        .map(|bot| bot.token)
    {
        return Some(token);
    }

    let json = read_legacy_bot_settings_json().ok()??;
    let entry = json.get(hash)?;
    entry
        .get("token")
        .and_then(|v| v.as_str())
        .map(String::from)
}

pub fn resolve_discord_bot_provider(token: &str) -> ProviderKind {
    load_bot_settings(token).provider
}
