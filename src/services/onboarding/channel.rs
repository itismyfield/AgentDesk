//! Discord token / guild / channel discovery handlers for the onboarding flow.

use axum::{Json, http::StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app_state::AppState;
use crate::error::{AppError, AppResult};

use super::{ChannelMapping, CompleteBody, load_onboarding_config};

pub(super) fn apply_runtime_config_defaults<R>(
    state: &AppState<R>,
    body: &CompleteBody,
) -> CompleteBody {
    let live = crate::config_live_reload::current();
    apply_config_defaults(live.as_deref().unwrap_or(&state.config), body)
}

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

/// An omitted guild may target another server without moving existing bots.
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

/// Categories participate in retry identity only when requested, so existing
/// uncategorized completion checkpoints keep their historical fingerprint.
pub(super) fn fingerprint_categories(payload: &mut serde_json::Value, channels: &[ChannelMapping]) {
    let categories: std::collections::BTreeMap<_, _> = channels
        .iter()
        .filter_map(|mapping| {
            mapping
                .category
                .as_ref()
                .map(|category| (mapping.role_id.trim(), category))
        })
        .collect();
    if !categories.is_empty() {
        payload["categories"] = json!(categories);
    }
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

/// POST /api/onboarding/validate-token
/// Validates a Discord bot token and returns bot info.
pub async fn validate_token(
    body: ValidateTokenBody,
) -> (StatusCode, Json<OnboardingValidateTokenResponse>) {
    let client = reqwest::Client::new();
    let resp = client
        .get("https://discord.com/api/v10/users/@me")
        .header("Authorization", format!("Bot {}", body.token))
        .send()
        .await;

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
pub struct ChannelsQuery {
    pub token: Option<String>,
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
    error: Option<&'static str>,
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
    // Use provided token or saved token
    let token = token.or_else(saved_onboarding_bot_token);

    let Some(token) = token else {
        return Err(AppError::bad_request("No token provided"));
    };

    let client = reqwest::Client::new();

    // Fetch guilds
    let guilds: Vec<serde_json::Value> = match client
        .get("https://discord.com/api/v10/users/@me/guilds")
        .header("Authorization", format!("Bot {}", token))
        .send()
        .await
    {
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

        // Fetch channels for this guild
        let channels: Vec<serde_json::Value> = match client
            .get(format!(
                "https://discord.com/api/v10/guilds/{guild_id}/channels"
            ))
            .header("Authorization", format!("Bot {}", token))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r.json().await.unwrap_or_default(),
            _ => Vec::new(),
        };

        // Filter text channels (type 0)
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
        .and_then(|root| load_onboarding_config(root).ok());
    let (name, token) = config
        .as_ref()
        .and_then(|config| config.discord.provider_bot(false))
        .map(|(name, bot)| (name, bot.token.as_deref()))
        .unwrap_or(("provider", None));
    crate::credential::resolve_bot_token(name, token)
}

/// GET /api/onboarding/channels
/// Fetches Discord guilds + text channels for the given bot token.
pub async fn channels(
    query: ChannelsQuery,
) -> AppResult<(StatusCode, Json<OnboardingChannelsResponse>)> {
    load_channels(query.token).await
}

/// POST /api/onboarding/channels
/// Fetches Discord guilds + text channels for the given bot token from request body.
pub async fn channels_post(
    body: ChannelsBody,
) -> AppResult<(StatusCode, Json<OnboardingChannelsResponse>)> {
    load_channels(body.token).await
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
            let policy = onboarding::OnboardingRerunPolicy::ReuseExisting;
            let ctx = onboarding::CompleteErrorContext {
                provider: "codex",
                rerun_policy: policy,
                explicit_rerun_policy: false,
            };
            let mut checkpoint = onboarding::build_onboarding_completion_state(
                "test",
                &body.guild_id,
                "codex",
                policy,
                onboarding::OnboardingCompletionStage::ChannelsResolved,
                false,
                false,
                None,
                &[],
            );
            let result = onboarding::persist_complete_filesystem_artifacts(
                &ctx,
                root,
                &body,
                "codex",
                &[],
                &mut checkpoint,
            );
            let saved = crate::config::load_from_path(&path).unwrap();
            assert_eq!(saved.discord.guild_id.as_deref(), Some(expected));
            assert_eq!(saved.onboarding.guild_id.as_deref(), Some("222"));
            result.map_err(|(status, _)| status).unwrap();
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
        let mut fingerprint = json!({"channels": []});
        fingerprint_categories(&mut fingerprint, &[plain]);
        assert_eq!(fingerprint, json!({"channels": []}));
    }

    #[tokio::test]
    async fn onboarding_routing_channel_creation_sends_configured_guild_and_category() {
        use axum::{Router, routing::get};
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let app = Router::new().route(
            "/guilds/222/channels",
            get(|| async {
                // Same name in another category must not swallow the requested placement.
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
        let result = super::super::resolve_channel_mapping(
            &reqwest::Client::new(),
            &body.token,
            &format!("http://{addr}"),
            &body.guild_id,
            &body.channels[0],
            None,
        )
        .await
        .unwrap();
        assert!(result.created);
        assert_eq!(result.channel_id, "888");
        let payload = rx.recv().await.unwrap();
        assert_eq!(
            payload,
            json!({"name": "dev-gem", "type": 0, "topic": "test topic", "parent_id": "333"})
        );
        server.abort();
    }
}
