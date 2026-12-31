use adk_runtime::services::discord_http::{
    GuildChannelAccess, build_discord_reqwest_client, guild_channel_access,
};
use axum::{Json, http::StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{AppError, AppResult};
use std::path::Path;

use super::{
    ChannelMapping, ChannelResolutionKind, CompleteBody, CompleteErrorContext, CompleteReply,
    OnboardingCompletionState, ResolvedChannelMapping, discord_api_base_url,
    discord_create_text_channel, discord_list_guild_channels, fail_and_persist_completion_state,
    init::{load_onboarding_config, onboarding_config_path},
    load_onboarding_completion_state, requested_channel_fingerprint,
};

pub(super) fn apply_config_defaults(
    config: &crate::config::Config,
    body: &CompleteBody,
) -> CompleteBody {
    let mut body = body.clone();
    body.runtime_guild_id = None;
    if body.guild_id.trim().is_empty() {
        body.runtime_guild_id = config
            .discord
            .guild_id
            .clone()
            .filter(|guild| !guild.trim().is_empty());
        body.guild_id = config
            .onboarding
            .effective_guild_id(&config.discord)
            .unwrap_or_default()
            .trim()
            .to_string();
    }
    if body
        .provider
        .as_deref()
        .is_none_or(|value| value.trim().is_empty())
    {
        body.provider = config
            .onboarding
            .effective_default_provider()
            .map(|provider| provider.as_str().to_string());
    }
    for mapping in &mut body.channels {
        if let Some(category) = &mapping.category {
            mapping.category = config
                .onboarding
                .resolve_category(category)
                .or_else(|| Some(category.clone()));
        }
    }
    body
}

pub(super) fn runtime_guild_id(body: &CompleteBody) -> &str {
    body.runtime_guild_id.as_deref().unwrap_or(&body.guild_id)
}

pub(super) fn create_payload(channel_name: &str, mapping: &ChannelMapping) -> serde_json::Value {
    let mut payload = json!({"name": channel_name, "type": 0});
    if let Some(topic) = mapping
        .description
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        payload["topic"] = json!(topic.chars().take(1024).collect::<String>());
    }
    if let Some(category) = &mapping.category {
        payload["parent_id"] = json!(category);
    }
    payload
}

pub(super) fn validate_category(mapping: &ChannelMapping) -> Result<(), String> {
    if let Some(category) = &mapping.category {
        if !super::is_discord_channel_id(category) {
            return Err(format!(
                "unknown or invalid category {category:?} for agent {:?}; use an onboarding.default_categories label or Discord category ID",
                mapping.role_id
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct ValidateTokenBody {
    pub token: String,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct OnboardingValidateTokenResponse {
    valid: bool,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    bot_id: Option<Option<String>>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    bot_name: Option<Option<String>>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    avatar: Option<Option<String>>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl OnboardingValidateTokenResponse {
    fn invalid(error: String) -> Self {
        Self {
            valid: false,
            bot_id: None,
            bot_name: None,
            avatar: None,
            error: Some(error),
        }
    }
}

pub async fn validate_token(
    body: ValidateTokenBody,
) -> (StatusCode, Json<OnboardingValidateTokenResponse>) {
    let client = build_discord_reqwest_client();
    let response = match super::discord_get(&client, &body.token, "/users/@me").await {
        Ok(r) if r.status().is_success() => {
            let user: serde_json::Value = r.json().await.unwrap_or(json!({}));
            let field = |key: &str| Some(user[key].as_str().map(str::to_owned));
            OnboardingValidateTokenResponse {
                valid: true,
                bot_id: field("id"),
                bot_name: field("username"),
                avatar: field("avatar"),
                error: None,
            }
        }
        Ok(r) => {
            OnboardingValidateTokenResponse::invalid(format!("Discord API error: {}", r.status()))
        }
        Err(e) => OnboardingValidateTokenResponse::invalid(format!("Request failed: {e}")),
    };
    (StatusCode::OK, Json(response))
}

#[derive(Debug, Deserialize)]
pub struct ChannelsBody {
    pub token: Option<String>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct OnboardingChannelsResponse {
    guilds: Vec<OnboardingGuild>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<&'static str>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
struct OnboardingGuild {
    id: String,
    name: String,
    channels: Vec<OnboardingChannel>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
struct OnboardingChannel {
    id: Option<String>,
    name: Option<String>,
    category_id: Option<String>,
}

pub async fn channels_post(
    body: ChannelsBody,
) -> AppResult<(StatusCode, Json<OnboardingChannelsResponse>)> {
    let token = body
        .token
        .or_else(saved_onboarding_bot_token)
        .ok_or_else(|| AppError::bad_request("No token provided"))?;
    let client = build_discord_reqwest_client();

    let guilds: Vec<serde_json::Value> =
        match super::discord_get(&client, &token, "/users/@me/guilds").await {
            Ok(r) if r.status().is_success() => r
                .json()
                .await
                .map_err(|_| AppError::bad_request("Recheck the Discord guild list"))?,
            _ => {
                return Ok((
                    StatusCode::OK,
                    Json(OnboardingChannelsResponse {
                        guilds: Vec::new(),
                        error: Some("Failed to fetch guilds"),
                    }),
                ));
            }
        };

    let mut result_guilds = Vec::new();
    for guild in &guilds {
        let guild_id = guild["id"].as_str().unwrap_or_default();
        let channels =
            discord_list_guild_channels(&client, &token, &discord_api_base_url(), guild_id)
                .await
                .map_err(|_| {
                    AppError::bad_request("Recheck Discord channel access and reload the list")
                })?;
        result_guilds.push(OnboardingGuild {
            id: guild_id.to_owned(),
            name: guild["name"].as_str().unwrap_or_default().to_owned(),
            channels: channels
                .into_iter()
                .filter(|c| c["type"].as_i64() == Some(0))
                .map(|c| OnboardingChannel {
                    id: c["id"].as_str().map(str::to_owned),
                    name: c["name"].as_str().map(str::to_owned),
                    category_id: c["parent_id"].as_str().map(str::to_owned),
                })
                .collect(),
        });
    }

    Ok((
        StatusCode::OK,
        Json(OnboardingChannelsResponse {
            guilds: result_guilds,
            error: None,
        }),
    ))
}

pub(super) fn saved_onboarding_bot_token() -> Option<String> {
    let config = crate::config::runtime_root()
        .as_ref()
        .and_then(|root| load_onboarding_config(&onboarding_config_path(root)).ok());
    let token = config
        .as_ref()
        .and_then(|config| config.discord.bots.get("provider"))
        .and_then(|bot| bot.token.as_deref());
    crate::credential::resolve_bot_token("provider", token)
}

pub(super) fn text_channel_name(name: &str) -> String {
    static PUNCTUATION: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"[\p{P}--[_-]]").expect("channel name punctuation")
    });
    PUNCTUATION
        .replace_all(name, "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
        .to_lowercase()
}

fn protects_plan(state: &OnboardingCompletionState) -> bool {
    state.stage != super::OnboardingCompletionStage::ChannelsResolved
        || state.channels.iter().any(|c| c.created)
}

pub(super) fn load_existing_completion_for_request(
    ctx: &CompleteErrorContext,
    root: &Path,
    request_fingerprint: &str,
    body: &CompleteBody,
) -> Result<Option<OnboardingCompletionState>, CompleteReply> {
    let existing_completion_state =
        load_onboarding_completion_state(root).map_err(|error| ctx.internal(error))?;

    if let Some(state) = existing_completion_state.as_ref()
        && state.partial_apply
        && state.request_fingerprint != request_fingerprint
    {
        let mut original = body.clone();
        for target in &mut original.channels {
            let name = text_channel_name(target.channel_name.trim().trim_start_matches('#'));
            if let Some(prior) = state.channels.iter().find(|c| {
                c.role_id == target.role_id
                    && text_channel_name(&c.requested_channel_name) == name
                    && (c.channel_id.is_empty() || c.channel_id == target.channel_id.trim())
                    && (c.created || c.resolution == ChannelResolutionKind::CreatedChannel)
            }) {
                target.channel_id.clear();
                target
                    .channel_name
                    .clone_from(&prior.requested_channel_name);
            }
        }
        if requested_channel_fingerprint(&original, &ctx.provider)
            .ok()
            .as_ref()
            != Some(&state.request_fingerprint)
        {
            if !protects_plan(state) {
                return Ok(None);
            }
            return Err(ctx.reply(
                StatusCode::CONFLICT, Some(state),
                Some("Restore the interrupted plan. For an unconfirmed creation, explicitly select the matching Discord channel and recheck permissions.".into()),
                Vec::new(),
            ));
        }
    }

    Ok(existing_completion_state)
}

pub(super) fn validate_unique_resolved_channels(
    resolved_channels: &[ResolvedChannelMapping],
) -> Result<(), String> {
    super::validate_unique_roles(resolved_channels.iter().map(|c| c.role_id.as_str()))?;
    let mut seen_channel_ids = std::collections::BTreeMap::new();

    for mapping in resolved_channels {
        if mapping.channel_id.is_empty() {
            continue;
        }
        if let Some(previous_role) =
            seen_channel_ids.insert(mapping.channel_id.clone(), mapping.role_id.clone())
        {
            return Err(format!(
                "channel '{}' is assigned to both '{}' and '{}'",
                mapping.channel_id, previous_role, mapping.role_id
            ));
        }
    }

    Ok(())
}

pub(super) async fn create_missing(
    body: &CompleteBody,
    ctx: &CompleteErrorContext,
    root: &Path,
    request_fingerprint: &str,
    resolved_channels: &mut [ResolvedChannelMapping],
    checkpoint: impl Fn(&[ResolvedChannelMapping]) -> Result<OnboardingCompletionState, CompleteReply>,
) -> Result<(), CompleteReply> {
    let current = load_existing_completion_for_request(ctx, root, request_fingerprint, body)?;
    if resolved_channels.iter().any(|c| c.channel_id.is_empty())
        && current.as_ref().is_some_and(|s| {
            s.request_fingerprint == request_fingerprint
                && s.channels.iter().any(|c| {
                    !c.channel_id.is_empty()
                        && !resolved_channels
                            .iter()
                            .any(|r| r.role_id == c.role_id && r.channel_id == c.channel_id)
                })
        })
    {
        return Err(ctx.reply(
            StatusCode::CONFLICT,
            current.as_ref(),
            Some("Channel bindings changed. Recheck before creating channels".into()),
            vec![],
        ));
    }
    let client = build_discord_reqwest_client();
    for (index, mapping) in body.channels.iter().enumerate() {
        if !resolved_channels[index].channel_id.is_empty() {
            continue;
        }
        let record = |channels: &[ResolvedChannelMapping]| {
            let progress = channels
                .iter()
                .enumerate()
                .filter(|(i, c)| *i == index || !c.channel_id.is_empty())
                .map(|(_, c)| c.clone())
                .collect::<Vec<_>>();
            checkpoint(&progress)
        };
        let mut intent = record(resolved_channels)?;
        let target = &mut resolved_channels[index];
        let new = discord_create_text_channel(
            &client,
            body.command_token.as_deref().unwrap_or_default(),
            &discord_api_base_url(),
            &body.guild_id,
            &target.channel_name,
            mapping,
        )
        .await;
        let Some(id) = new
            .as_ref()
            .ok()
            .and_then(|value| value["id"].as_str())
            .filter(|id| id.parse::<std::num::NonZeroU64>().is_ok())
        else {
            let action = if protects_plan(&intent) {
                "Keep the same plan and select any unconfirmed channel by ID if present."
            } else {
                "Retry if absent or choose an existing channel instead."
            };
            return Err(fail_and_persist_completion_state(
                ctx,
                root,
                &mut intent,
                format!("Discord creation unconfirmed. Refresh the channel list. {action}"),
            ));
        };
        target.channel_id = id.into();
        target.created = true;
        record(resolved_channels)?;
    }
    Ok(())
}

pub(super) async fn targets(
    body: &CompleteBody,
    checkpoint: Option<&super::OnboardingCompletionState>,
) -> Result<Vec<super::ResolvedChannelMapping>, String> {
    let denied = "Check Discord bot tokens, guild membership, Message Content intent, View Channel, Read Message History, Send Messages and Manage Channels for creation";
    let id = body
        .guild_id
        .trim()
        .parse::<std::num::NonZeroU64>()
        .map_err(|_| "Invalid guild ID")?;
    let command = body
        .command_token
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or("Provide command_token")?;
    let tokens = [
        Some(command),
        Some(body.token.as_str()),
        body.provider_token_2.as_deref(),
        body.provider_token_3.as_deref(),
        body.notify_token.as_deref(),
    ];
    let mut distinct = std::collections::BTreeSet::new();
    if tokens.into_iter().flatten().any(|token| {
        !distinct.insert(token) || token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic())
    }) {
        return Err(denied.into());
    }
    let (channels, guild_create) = guild_channel_access(
        id.get(),
        command,
        &tokens,
        body.notify_token.as_deref(),
        denied,
    )
    .await?;
    resolve_targets(body, checkpoint, &channels, |scope, creating| {
        scope.map_or(guild_create, |channel| {
            if creating {
                channel.create_allowed
            } else {
                channel.use_allowed
            }
        })
    })
}
fn resolve_targets(
    body: &CompleteBody,
    checkpoint: Option<&super::OnboardingCompletionState>,
    channels: &[GuildChannelAccess],
    permitted: impl Fn(Option<&GuildChannelAccess>, bool) -> bool,
) -> Result<Vec<super::ResolvedChannelMapping>, String> {
    use super::ChannelResolutionKind::*;
    let denied =
        "Check View Channel, Read Message History, Send Messages and Manage Channels for creation";
    let mut resolved = Vec::new();
    for m in &body.channels {
        let name = text_channel_name(&super::desired_channel_name(m)?);
        let provided = super::is_discord_channel_id(&m.channel_id);
        let prior = checkpoint.and_then(|s| {
            s.channels.iter().find(|c| {
                c.role_id == m.role_id
                    && text_channel_name(&c.requested_channel_name) == name
                    && (!provided || c.channel_id.is_empty() || c.channel_id == m.channel_id.trim())
            })
        });
        let wanted = prior
            .filter(|c| !c.channel_id.is_empty())
            .map(|c| c.channel_id.as_str())
            .or_else(|| provided.then_some(m.channel_id.trim()));
        let mut matches = channels.iter().filter(|c| {
            c.text
                && wanted.map_or_else(
                    || text_channel_name(&c.name) == name,
                    |v| c.id.to_string() == v,
                )
                && m.category
                    .as_ref()
                    .is_none_or(|v| c.parent_id.is_some_and(|p| p.to_string() == *v))
        });
        let current = matches.next();
        if matches.next().is_some() || (wanted.is_some() && current.is_none()) {
            return Err("Select a unique text channel in this guild and category".into());
        }
        if prior.is_some_and(|c| c.channel_id.is_empty())
            && current.is_some_and(|c| text_channel_name(&c.name) != name)
        {
            return Err("Select the channel matching the interrupted creation".into());
        }
        let scope = match (&m.category, current) {
            (Some(parent), None) => Some(
                channels
                    .iter()
                    .find(|c| c.category && c.id.to_string() == *parent)
                    .ok_or(denied)?,
            ),
            _ => current,
        };
        if !permitted(scope, current.is_none()) {
            return Err(denied.into());
        }
        let mut target = match current {
            Some(c) => m.resolved(
                &c.id.to_string(),
                &c.name,
                if prior.is_some_and(|c| !c.channel_id.is_empty()) {
                    Checkpoint
                } else if provided {
                    ProvidedId
                } else {
                    ExistingChannel
                },
            )?,
            None => m.resolved("", &name, CreatedChannel)?,
        };
        target.created = prior.is_some_and(|c| c.created);
        resolved.push(target);
    }
    validate_unique_resolved_channels(&resolved)?;
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::AppState;

    fn request() -> CompleteBody {
        serde_json::from_value(json!({
            "token": "test-token", "channels": [{
                "channel_id": "", "channel_name": "dev-gem", "role_id": "dev",
                "description": "test topic", "category": "dev"
            }]
        }))
        .unwrap()
    }

    fn config() -> crate::config::Config {
        serde_yaml::from_str("server: {}\ndiscord: {guild_id: '111'}\nonboarding:\n  guild_id: '222'\n  default_provider: codex\n  default_categories: {dev: '333'}\n").unwrap()
    }

    #[tokio::test]
    async fn onboarding_complete_rejects_retired_config_default_before_persistence() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let mut config = config();
        config.onboarding.default_provider = Some("qwen".into());
        let state = AppState::<()> {
            pg_pool: None,
            config: std::sync::Arc::new(config),
            broadcast_tx: crate::eventbus::new_broadcast(),
            batch_buffer: Default::default(),
            health_registry: None,
            cluster_instance_id: None,
        };
        let body = request();
        assert_eq!(body.provider, None);
        let (status, Json(response)) =
            super::super::complete(state.pg_pool_ref(), &state.config, body).await;
        let response = json!(response);

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(response["provider"], "qwen");
        assert_eq!(
            response["error"],
            "provider \"qwen\" is retired; select a supported provider"
        );
        assert_eq!(response["partial_apply"], false);
        assert_eq!(response["completion_state"], serde_json::Value::Null);
        assert!(response.get("checklist").is_none());
        assert!(response.get("artifacts").is_none());
        assert!(!crate::runtime_layout::config_dir(root.path()).exists());
    }

    #[tokio::test]
    async fn onboarding_complete_requires_postgres_before_any_apply() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let state = AppState::<()> {
            pg_pool: None,
            config: std::sync::Arc::new(config()),
            broadcast_tx: crate::eventbus::new_broadcast(),
            batch_buffer: Default::default(),
            health_registry: None,
            cluster_instance_id: None,
        };
        let mut body = request();
        body.channels.clear();
        let (status, Json(response)) =
            super::super::complete(state.pg_pool_ref(), &state.config, body).await;
        let response = json!(response);
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(response["error"].as_str().unwrap().contains("PostgreSQL"));
        assert_eq!(response["partial_apply"], false);
        assert!(response["completion_state"].is_null());
        assert!(!crate::runtime_layout::config_dir(root.path()).exists());
    }

    #[test]
    fn onboarding_routing_guild_override_preserves_runtime_and_artifacts() {
        use crate::services::onboarding;
        for (existing, explicit, expected) in [
            (Some("111"), None, "111"),
            (Some("111"), Some("444"), "444"),
            (None, None, "222"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let mut config = config();
            config.discord.guild_id = existing.map(str::to_string);
            config.server.auth_token = Some("server-secret".to_string());
            std::fs::create_dir_all(crate::runtime_layout::config_dir(root)).unwrap();
            let path = onboarding::onboarding_config_path(root);
            crate::config::save_to_path(&path, &config).unwrap();
            let mut requested = request();
            requested.channels.clear();
            requested.guild_id = explicit.unwrap_or_default().into();
            let body = apply_config_defaults(&config, &requested);
            assert_eq!(body.guild_id, explicit.unwrap_or("222"));
            let result =
                onboarding::persist_complete_filesystem_artifacts(root, &body, "codex", &[]);
            let saved = crate::config::load_from_path(&path).unwrap();
            assert_eq!(saved.discord.guild_id.as_deref(), Some(expected));
            assert_eq!(saved.onboarding.guild_id.as_deref(), Some("222"));
            result.unwrap();
            assert_eq!(
                saved.discord.bots["provider"].token.as_deref(),
                Some(body.token.as_str())
            );
            assert_eq!(saved.server.auth_token.as_deref(), Some("server-secret"));
        }
    }

    #[test]
    fn onboarding_routing_defaults_and_category_retry_identity() {
        let config = config();
        let body = apply_config_defaults(&config, &request());
        assert_eq!(body.guild_id, "222");
        assert_eq!(body.provider.as_deref(), Some("codex"));
        assert_eq!(body.channels[0].category.as_deref(), Some("333"));
        let first = super::super::requested_channel_fingerprint(&body, "codex").unwrap();
        let mut whitespace = body.clone();
        whitespace.channels[0].role_id.push(' ');
        assert_eq!(
            first,
            super::super::requested_channel_fingerprint(&whitespace, "codex").unwrap()
        );
        let mut other = body.clone();
        other.channels[0].category = Some("444".into());
        assert_ne!(
            first,
            super::super::requested_channel_fingerprint(&other, "codex").unwrap()
        );
        other.guild_id = "555".into();
        other.provider = Some("claude".into());
        let explicit = apply_config_defaults(&config, &other);
        assert_eq!(explicit.guild_id, "555");
        assert_eq!(explicit.provider.as_deref(), Some("claude"));
        other.channels[0].category = Some("missing".into());
        assert!(
            super::super::requested_channel_fingerprint(
                &apply_config_defaults(&config, &other),
                "claude"
            )
            .unwrap_err()
            .contains("invalid category")
        );
        let mut fallback = config.clone();
        fallback.onboarding.guild_id = None;
        assert_eq!(apply_config_defaults(&fallback, &request()).guild_id, "111");
        let mut plain = body.channels[0].clone();
        plain.category = None;
        assert_eq!(
            create_payload("dev-gem", &plain),
            json!({"name": "dev-gem", "type": 0, "topic": "test topic"})
        );
    }

    fn interrupted_creation(name: &str) -> (CompleteBody, OnboardingCompletionState) {
        use super::super::{
            OnboardingCompletionStage, OnboardingRerunPolicy, build_onboarding_completion_state,
        };
        let mut body = request();
        body.channels[0].category = None;
        body.channels[0].channel_name = name.into();
        let intent = resolve_targets(&body, None, &[], |_, _| true).unwrap();
        let state = build_onboarding_completion_state(
            "request",
            "111",
            "codex",
            OnboardingRerunPolicy::ReuseExisting,
            OnboardingCompletionStage::ChannelsResolved,
            true,
            &intent,
        );
        (body, state)
    }

    #[test]
    fn rejected_creation_can_be_retried_when_no_channel_exists() {
        let (body, state) = interrupted_creation("My Channel");
        let retry = resolve_targets(&body, Some(&state), &[], |_, creating| creating).unwrap();
        assert_eq!(retry[0].resolution, ChannelResolutionKind::CreatedChannel);
        assert!(retry[0].channel_id.is_empty());
        let listed = [GuildChannelAccess {
            id: 777,
            name: "my-channel".into(),
            text: true,
            ..Default::default()
        }];
        let found = resolve_targets(&body, Some(&state), &listed, |_, creating| !creating).unwrap();
        assert_eq!(found[0].channel_id, "777");
        assert_eq!(found[0].resolution, ChannelResolutionKind::ExistingChannel);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejected_creation_does_not_block_a_different_plan() {
        use super::super::{
            OnboardingCompletionStage, build_onboarding_completion_state,
            save_onboarding_completion_state, validate_complete_request,
        };
        use axum::{Router, routing::post};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let _env = root.set_value("AGENTDESK_DISCORD_API_BASE_URL", &base);
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let app = Router::new().route(
            "/api/v10/guilds/222/channels",
            post(move || async move {
                if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                    (StatusCode::BAD_REQUEST, Json(json!({"code":30013})))
                } else {
                    (StatusCode::OK, Json(json!({"id":"888"})))
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut body = request();
        body.guild_id = "222".into();
        body.command_token = Some("command-token".into());
        body.channels[0].category = None;
        let (ctx, fp) = validate_complete_request(&body, "codex").ok().unwrap();
        let mut other = body.clone();
        other.channels[0].channel_id = "777".into();
        other.channels[0].channel_name = "general".into();
        let changed = requested_channel_fingerprint(&other, "codex").unwrap();
        let mut targets = resolve_targets(&body, None, &[], |_, _| true).unwrap();
        for created in [false, true] {
            let result = create_missing(&body, &ctx, root.path(), &fp, &mut targets, |progress| {
                let state = build_onboarding_completion_state(
                    &fp,
                    "222",
                    "codex",
                    ctx.policy.applied,
                    OnboardingCompletionStage::ChannelsResolved,
                    true,
                    progress,
                );
                save_onboarding_completion_state(root.path(), &state).unwrap();
                Ok(state)
            })
            .await;
            assert_eq!(calls.load(Ordering::SeqCst), if created { 2 } else { 1 });
            assert_eq!(result.is_ok(), created);
            let next = load_existing_completion_for_request(&ctx, root.path(), &changed, &other);
            assert_eq!(
                next.err().map(|e| e.0),
                created.then_some(StatusCode::CONFLICT)
            );
        }
        server.abort();
    }

    #[test]
    fn interrupted_creation_recognizes_a_channel_without_punctuation() {
        let (body, state) = interrupted_creation("dev.cc");
        let listed = [GuildChannelAccess {
            id: 777,
            name: "devcc".into(),
            text: true,
            ..Default::default()
        }];
        let retry = resolve_targets(&body, Some(&state), &listed, |_, _| true).unwrap();
        assert_eq!(retry[0].channel_id, "777");
        assert_eq!(retry[0].resolution, ChannelResolutionKind::ExistingChannel);
    }

    #[test]
    fn explicit_and_checkpoint_channel_ids_require_current_access() {
        use super::super::{
            ChannelResolutionKind, OnboardingCompletionStage, OnboardingRerunPolicy,
            build_onboarding_completion_state,
        };
        let mut body = request();
        let channel = GuildChannelAccess {
            id: 777,
            name: "dev-gem".into(),
            text: true,
            ..Default::default()
        };
        body.channels[0].category = None;
        body.channels[0].channel_id = "777".into();
        let channels = [channel];
        assert!(resolve_targets(&body, None, &channels, |_, _| false).is_err());
        assert!(resolve_targets(&body, None, &[], |_, _| true).is_err());
        body.channels[0].channel_id.clear();
        let found = resolve_targets(&body, None, &channels, |_, creating| !creating).unwrap();
        let state = build_onboarding_completion_state(
            "request",
            "111",
            "codex",
            OnboardingRerunPolicy::ReuseExisting,
            OnboardingCompletionStage::ChannelsResolved,
            true,
            &found,
        );
        assert!(resolve_targets(&body, Some(&state), &[], |_, _| true).is_err());
        assert!(resolve_targets(&body, Some(&state), &channels, |_, _| false).is_err());
        let reused =
            resolve_targets(&body, Some(&state), &channels, |_, creating| !creating).unwrap();
        assert_eq!(reused[0].resolution, ChannelResolutionKind::Checkpoint);
        assert_eq!(reused[0].channel_id, "777");
    }

    #[tokio::test]
    async fn onboarding_routing_channel_creation_sends_configured_guild_and_category() {
        use axum::{Router, routing::get};
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let app = Router::new().route(
            "/guilds/222/channels",
            get(|| async {
                Json(json!([{"id": "777", "name": "dev-gem", "type": 0, "parent_id": "999"}]))
            })
            .post(move |Json(payload): Json<serde_json::Value>| async move {
                tx.send(payload).await.unwrap();
                Json(json!({"id": "888", "name": "dev-gem"}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let body = apply_config_defaults(&config(), &request());
        let name = super::super::desired_channel_name(&body.channels[0]).unwrap();
        let url = format!("http://{addr}");
        let client = reqwest::Client::new();
        let listed = discord_list_guild_channels(&client, &body.token, &url, &body.guild_id)
            .await
            .unwrap();
        let other = GuildChannelAccess {
            id: 777,
            name: listed[0]["name"].as_str().unwrap().into(),
            parent_id: Some(listed[0]["parent_id"].as_str().unwrap().parse().unwrap()),
            text: true,
            ..Default::default()
        };
        let category = GuildChannelAccess {
            id: 333,
            category: true,
            ..Default::default()
        };
        let targets = resolve_targets(&body, None, &[other, category], |scope, creating| {
            creating && scope.is_some_and(|c| c.id == 333)
        })
        .unwrap();
        assert!(targets[0].channel_id.is_empty());
        let result = super::super::discord_create_text_channel(
            &client,
            &body.token,
            &url,
            &body.guild_id,
            &name,
            &body.channels[0],
        )
        .await
        .unwrap();
        assert_eq!(result["id"], "888");
        let payload = rx.recv().await.unwrap();
        assert_eq!(
            payload,
            json!({"name": "dev-gem", "type": 0, "topic": "test topic", "parent_id": "333"})
        );
        server.abort();
    }
}
