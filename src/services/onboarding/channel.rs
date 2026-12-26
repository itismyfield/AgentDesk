use axum::{Json, http::StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[cfg(test)]
use crate::app_state::AppState;
use crate::error::{AppError, AppResult};

use super::{
    ChannelMapping, CompleteBody, DISCORD_API_BASE, discord_list_guild_channels,
    init::{load_onboarding_config, onboarding_config_path},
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
    let client = reqwest::Client::new();
    let resp = super::discord_get(&client, &body.token, "/users/@me").await;

    match resp {
        Ok(r) if r.status().is_success() => {
            let user: serde_json::Value = r.json().await.unwrap_or(json!({}));
            (
                StatusCode::OK,
                Json(OnboardingValidateTokenResponse {
                    valid: true,
                    bot_id: Some(user.get("id").and_then(|v| v.as_str()).map(str::to_owned)),
                    bot_name: Some(
                        user.get("username")
                            .and_then(|v| v.as_str())
                            .map(str::to_owned),
                    ),
                    avatar: Some(
                        user.get("avatar")
                            .and_then(|v| v.as_str())
                            .map(str::to_owned),
                    ),
                    error: None,
                }),
            )
        }
        Ok(r) => {
            let status = r.status();
            (
                StatusCode::OK,
                Json(OnboardingValidateTokenResponse::invalid(format!(
                    "Discord API error: {status}"
                ))),
            )
        }
        Err(e) => (
            StatusCode::OK,
            Json(OnboardingValidateTokenResponse::invalid(format!(
                "Request failed: {e}"
            ))),
        ),
    }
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

async fn load_channels(
    token: Option<String>,
) -> AppResult<(StatusCode, Json<OnboardingChannelsResponse>)> {
    let token = token.or_else(saved_onboarding_bot_token);

    let Some(token) = token else {
        return Err(AppError::bad_request("No token provided"));
    };

    let client = reqwest::Client::new();

    let guilds: Vec<serde_json::Value> =
        match super::discord_get(&client, &token, "/users/@me/guilds").await {
            Ok(r) if r.status().is_success() => r.json().await.unwrap_or_default(),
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
        let guild_id = guild.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let guild_name = guild.get("name").and_then(|v| v.as_str()).unwrap_or("");

        let channels = discord_list_guild_channels(&client, &token, DISCORD_API_BASE, guild_id)
            .await
            .unwrap_or_default();

        let text_channels: Vec<OnboardingChannel> = channels
            .into_iter()
            .filter(|c| c.get("type").and_then(|v| v.as_i64()) == Some(0))
            .map(|c| {
                let parent = c
                    .get("parent_id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                OnboardingChannel {
                    id: c.get("id").and_then(|v| v.as_str()).map(str::to_owned),
                    name: c.get("name").and_then(|v| v.as_str()).map(str::to_owned),
                    category_id: parent,
                }
            })
            .collect();

        result_guilds.push(OnboardingGuild {
            id: guild_id.to_owned(),
            name: guild_name.to_owned(),
            channels: text_channels,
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

pub async fn channels_post(
    body: ChannelsBody,
) -> AppResult<(StatusCode, Json<OnboardingChannelsResponse>)> {
    load_channels(body.token).await
}

pub(super) async fn targets(
    body: &CompleteBody,
    checkpoint: Option<&super::OnboardingCompletionState>,
) -> Result<Vec<super::ResolvedChannelMapping>, String> {
    use super::admitted;
    use poise::serenity_prelude::{ApplicationFlags as Flags, GuildId, Http};
    let denied = "Check Discord bot tokens, guild membership, Message Content intent, View Channel, Read Message History, Send Messages and Manage Channels for creation";
    let id = body
        .guild_id
        .trim()
        .parse::<std::num::NonZeroU64>()
        .map_err(|_| "Invalid guild ID")?;
    let id = GuildId::new(id.get());
    let command = body
        .command_token
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or("Provide command_token")?;
    let tokens = [
        Some(command),
        Some(body.token.as_str()),
        body.provider_token_2.as_deref(),
        body.notify_token.as_deref(),
    ];
    let mut distinct = std::collections::BTreeSet::new();
    if tokens.into_iter().flatten().any(|token| {
        !distinct.insert(token) || token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic())
    }) {
        return Err(denied.into());
    }
    let http = Http::new(command);
    let guild = admitted(http.get_guild(id)).await.map_err(|_| denied)?;
    let channels = admitted(http.get_channels(id)).await.map_err(|_| denied)?;
    let mut members = Vec::new();
    for token in tokens.into_iter().flatten() {
        let http = Http::new(token);
        let bot = admitted(http.get_current_user())
            .await
            .map_err(|_| denied)?;
        if token != command && body.notify_token.as_deref() != Some(token) {
            let app = admitted(http.get_current_application_info())
                .await
                .map_err(|_| denied)?;
            if !app.flags.is_some_and(|flags| {
                flags.intersects(
                    Flags::GATEWAY_MESSAGE_CONTENT | Flags::GATEWAY_MESSAGE_CONTENT_LIMITED,
                )
            }) {
                return Err("Enable the provider bot Message Content intent and recheck".into());
            }
        }
        let member = admitted(http.get_member(id, bot.id))
            .await
            .map_err(|_| denied)?;
        members.push(member);
    }
    resolve_targets(body, checkpoint, &channels, |scope, creating| {
        members.iter().enumerate().all(|(i, member)| {
            use poise::serenity_prelude::Permissions;
            let rights = scope.map_or_else(
                || guild.member_permissions(member),
                |c| guild.user_permissions_in(c, member),
            );
            rights.contains(
                Permissions::VIEW_CHANNEL
                    | Permissions::READ_MESSAGE_HISTORY
                    | Permissions::SEND_MESSAGES,
            ) && (i != 0 || !creating || rights.contains(Permissions::MANAGE_CHANNELS))
        })
    })
}
use poise::serenity_prelude::{ChannelType, GuildChannel};
fn resolve_targets(
    body: &CompleteBody,
    checkpoint: Option<&super::OnboardingCompletionState>,
    channels: &[GuildChannel],
    permitted: impl Fn(Option<&GuildChannel>, bool) -> bool,
) -> Result<Vec<super::ResolvedChannelMapping>, String> {
    use super::ChannelResolutionKind::*;
    let denied =
        "Check View Channel, Read Message History, Send Messages and Manage Channels for creation";
    let mut resolved = Vec::new();
    for m in &body.channels {
        let name = super::desired_channel_name(m)?;
        let provided = super::is_discord_channel_id(&m.channel_id);
        let prior = checkpoint.and_then(|s| {
            s.channels.iter().find(|c| {
                c.role_id == m.role_id
                    && c.requested_channel_name == name
                    && (!provided || c.channel_id == m.channel_id.trim())
            })
        });
        let wanted = prior
            .map(|c| c.channel_id.as_str())
            .or_else(|| provided.then_some(m.channel_id.trim()));
        let mut matches = channels.iter().filter(|c| {
            c.kind == ChannelType::Text
                && wanted.map_or(c.name == name, |v| c.id.to_string() == v)
                && m.category
                    .as_ref()
                    .is_none_or(|v| c.parent_id.is_some_and(|p| p.to_string() == *v))
        });
        let current = matches.next();
        if matches.next().is_some() || (wanted.is_some() && current.is_none()) {
            return Err("Select a unique text channel in this guild and category".into());
        }
        let scope = match (&m.category, current) {
            (Some(parent), None) => Some(
                channels
                    .iter()
                    .find(|c| c.kind == ChannelType::Category && c.id.to_string() == *parent)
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
                if prior.is_some() {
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
    super::validate_unique_resolved_channels(&resolved)?;
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let (status, Json(response)) = super::super::complete(&state, body).await;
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
        let (status, Json(response)) = super::super::complete(&state, body).await;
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

    #[test]
    fn explicit_and_checkpoint_channel_ids_require_current_access() {
        use super::super::{
            ChannelResolutionKind, OnboardingCompletionStage, OnboardingRerunPolicy,
            build_onboarding_completion_state,
        };
        let mut body = request();
        let mut channel = GuildChannel::default();
        channel.id = poise::serenity_prelude::ChannelId::new(777);
        channel.name = "dev-gem".into();
        channel.kind = ChannelType::Text;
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
        use poise::serenity_prelude::ChannelId;
        let mut other = GuildChannel::default();
        other.id = ChannelId::new(777);
        other.name = listed[0]["name"].as_str().unwrap().into();
        other.parent_id = Some(ChannelId::new(
            listed[0]["parent_id"].as_str().unwrap().parse().unwrap(),
        ));
        other.kind = ChannelType::Text;
        let mut category = GuildChannel::default();
        category.kind = ChannelType::Category;
        category.id = ChannelId::new(333);
        let targets = resolve_targets(&body, None, &[other, category], |scope, creating| {
            creating && scope.is_some_and(|c| c.id.get() == 333)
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
