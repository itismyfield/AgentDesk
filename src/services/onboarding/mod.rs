//! Onboarding service.
//!
//! Historically a single 5000+ LOC file, this module is in the process of
//! being split into focused sub-modules. Today the bulk of the logic
//! (`status`, `draft_*`, `complete`, conflict detection, channel mapping,
//! persistence, tests) still lives here, with self-contained handlers
//! extracted to siblings.
//!
//! All public exports are preserved at the `crate::services::onboarding`
//! module path so existing callers (e.g. `src/server/routes/onboarding.rs`)
//! keep working without import changes.

mod channel;
mod provider;

pub use channel::{
    ChannelsBody, ChannelsQuery, OnboardingChannelsResponse, OnboardingValidateTokenResponse,
    ValidateTokenBody, channels, channels_post, validate_token,
};
pub use provider::{
    CheckProviderBody, GeneratePromptBody, OnboardingPromptResponse,
    OnboardingProviderCheckResponse, check_provider, generate_prompt,
};

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{Json, http::StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::app_state::AppState;
use crate::error::{AppError, AppResult};
use crate::utils::discord::parse_owner_id;

const DISCORD_API_BASE: &str = "https://discord.com/api/v10";
const ONBOARDING_DRAFT_VERSION: u8 = 1;
const MAX_ONBOARDING_DRAFT_BYTES: usize = 128 * 1024;
const MAX_ONBOARDING_DRAFT_PROVIDER_BOTS: usize = 4;
const MAX_ONBOARDING_DRAFT_AGENTS: usize = 64;
const MAX_ONBOARDING_DRAFT_CHANNEL_ASSIGNMENTS: usize = 64;
const MAX_ONBOARDING_DRAFT_PROVIDER_STATUSES: usize = 8;
const MAX_ONBOARDING_DRAFT_FUTURE_SKEW_MS: i64 = 5 * 60 * 1000;
const ONBOARDING_NEW_AGENT_STATUS: &str = "idle";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
struct OnboardingDraftBotInfo {
    valid: bool,
    bot_id: Option<String>,
    bot_name: Option<String>,
    error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct OnboardingDraftProviderBot {
    provider: String,
    token: String,
    bot_info: Option<OnboardingDraftBotInfo>,
}

impl Default for OnboardingDraftProviderBot {
    fn default() -> Self {
        Self {
            provider: "claude".to_string(),
            token: String::new(),
            bot_info: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
struct OnboardingDraftProviderStatus {
    installed: bool,
    logged_in: bool,
    version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
struct OnboardingDraftAgent {
    id: String,
    name: String,
    name_en: Option<String>,
    description: String,
    description_en: Option<String>,
    prompt: String,
    custom: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
struct OnboardingDraftChannelAssignment {
    agent_id: String,
    agent_name: String,
    recommended_name: String,
    channel_id: String,
    channel_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct OnboardingDraft {
    version: u8,
    updated_at_ms: i64,
    step: u8,
    #[serde(alias = "command_bots")]
    provider_bots: Vec<OnboardingDraftProviderBot>,
    announce_token: String,
    notify_token: String,
    announce_bot_info: Option<OnboardingDraftBotInfo>,
    notify_bot_info: Option<OnboardingDraftBotInfo>,
    provider_statuses: BTreeMap<String, OnboardingDraftProviderStatus>,
    selected_template: Option<String>,
    agents: Vec<OnboardingDraftAgent>,
    custom_name: String,
    custom_desc: String,
    custom_name_en: String,
    custom_desc_en: String,
    expanded_agent: Option<String>,
    selected_guild: String,
    channel_assignments: Vec<OnboardingDraftChannelAssignment>,
    owner_id: String,
    has_existing_setup: bool,
    confirm_rerun_overwrite: bool,
}

impl OnboardingDraft {
    fn normalize(mut self) -> Result<Self, String> {
        if self.version != ONBOARDING_DRAFT_VERSION {
            return Err(format!(
                "unsupported onboarding draft version '{}'",
                self.version
            ));
        }
        self.step = self.step.clamp(1, 5);
        let now = now_unix_ms();
        self.updated_at_ms = if self.updated_at_ms > 0 {
            self.updated_at_ms
                .min(now.saturating_add(MAX_ONBOARDING_DRAFT_FUTURE_SKEW_MS))
        } else {
            now
        };
        if self.provider_bots.is_empty() {
            self.provider_bots
                .push(OnboardingDraftProviderBot::default());
        }
        if self.provider_bots.len() > MAX_ONBOARDING_DRAFT_PROVIDER_BOTS {
            return Err(format!(
                "onboarding draft exceeds max provider bot entries ({MAX_ONBOARDING_DRAFT_PROVIDER_BOTS})"
            ));
        }
        if self.agents.len() > MAX_ONBOARDING_DRAFT_AGENTS {
            return Err(format!(
                "onboarding draft exceeds max agents ({MAX_ONBOARDING_DRAFT_AGENTS})"
            ));
        }
        if self.channel_assignments.len() > MAX_ONBOARDING_DRAFT_CHANNEL_ASSIGNMENTS {
            return Err(format!(
                "onboarding draft exceeds max channel assignments ({MAX_ONBOARDING_DRAFT_CHANNEL_ASSIGNMENTS})"
            ));
        }
        if self.provider_statuses.len() > MAX_ONBOARDING_DRAFT_PROVIDER_STATUSES {
            return Err(format!(
                "onboarding draft exceeds max provider statuses ({MAX_ONBOARDING_DRAFT_PROVIDER_STATUSES})"
            ));
        }
        self.owner_id = self.owner_id.trim().to_string();
        parse_owner_id(Some(self.owner_id.as_str()))?;
        let payload_size = serde_json::to_vec(&self)
            .map_err(|error| {
                format!("failed to serialize onboarding draft for validation: {error}")
            })?
            .len();
        if payload_size > MAX_ONBOARDING_DRAFT_BYTES {
            return Err(format!(
                "onboarding draft exceeds max payload size ({} bytes)",
                MAX_ONBOARDING_DRAFT_BYTES
            ));
        }
        Ok(self)
    }

    fn redact_secrets(mut self) -> Self {
        for bot in &mut self.provider_bots {
            bot.token.clear();
        }
        self.announce_token.clear();
        self.notify_token.clear();
        self
    }
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum OnboardingSetupMode {
    Fresh,
    Rerun,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum OnboardingResumeState {
    None,
    DraftAvailable,
    PartialApply,
}

fn onboarding_setup_mode(completed: bool) -> OnboardingSetupMode {
    if completed {
        OnboardingSetupMode::Rerun
    } else {
        OnboardingSetupMode::Fresh
    }
}

fn onboarding_resume_state(
    draft_available: bool,
    completion_state: Option<&OnboardingCompletionState>,
) -> OnboardingResumeState {
    if completion_state
        .map(|state| state.partial_apply)
        .unwrap_or(false)
    {
        OnboardingResumeState::PartialApply
    } else if draft_available {
        OnboardingResumeState::DraftAvailable
    } else {
        OnboardingResumeState::None
    }
}

fn sanitize_legacy_owner_id(owner_id: Option<String>) -> Option<String> {
    let value = owner_id?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    parse_owner_id(Some(trimmed)).ok().flatten()?;
    Some(trimmed.to_string())
}

fn sanitize_draft_owner_id(owner_id: &str) -> String {
    let trimmed = owner_id.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if parse_owner_id(Some(trimmed)).ok().flatten().is_some() {
        trimmed.to_string()
    } else {
        String::new()
    }
}

fn onboarding_draft_secret_policy_value() -> serde_json::Value {
    json!({
        "stores_raw_tokens": false,
        "returns_raw_tokens_in_draft": false,
        "masked_in_status_after_completion": true,
        "cleared_on_complete": true,
        "cleared_on_delete": true,
    })
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
struct OnboardingAgent {
    agent_id: String,
    name: Option<String>,
    channel_id: Option<String>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
struct BotProviders {
    provider: Option<String>,
    provider2: Option<String>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize, Default)]
struct RedactedBotTokens {
    provider: (),
    announce: (),
    notify: (),
    provider2: (),
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct OnboardingConnectionStatus {
    completed: bool,
    agent_count: i64,
    bot_tokens: RedactedBotTokens,
    bot_providers: BotProviders,
    guild_id: Option<String>,
    owner_id: Option<String>,
    agents: Vec<OnboardingAgent>,
    draft_available: bool,
    setup_mode: OnboardingSetupMode,
    resume_state: OnboardingResumeState,
    completion_state: serde_json::Value,
    partial_apply: bool,
    retry_recommended: bool,
    rerun_policy: serde_json::Value,
}

pub async fn status<R>(
    state: &AppState<R>,
) -> AppResult<(StatusCode, Json<OnboardingConnectionStatus>)> {
    if let Some(pool) = state.pg_pool_ref() {
        return status_pg(pool)
            .await
            .map(|value| (StatusCode::OK, Json(value)))
            .map_err(AppError::internal);
    }

    status_config()
        .map(|value| (StatusCode::OK, Json(value)))
        .map_err(AppError::internal)
}

async fn pg_kv_value(pool: &sqlx::PgPool, key: &str) -> Result<Option<String>, String> {
    sqlx::query_scalar::<_, String>("SELECT value FROM kv_meta WHERE key = $1 LIMIT 1")
        .bind(key)
        .fetch_optional(pool)
        .await
        .map_err(|error| format!("load postgres kv_meta {key}: {error}"))
}

async fn onboarding_has_agents_pg(pool: &sqlx::PgPool) -> Result<bool, String> {
    sqlx::query_scalar::<_, bool>("SELECT COUNT(*) > 0 FROM agents")
        .fetch_one(pool)
        .await
        .map_err(|error| format!("check postgres onboarding agents: {error}"))
}

async fn status_pg(pool: &sqlx::PgPool) -> Result<OnboardingConnectionStatus, String> {
    let has_bots = onboarding_has_agents_pg(pool).await?;
    let guild_id = pg_kv_value(pool, "onboarding_guild_id").await?;
    let owner_id = sanitize_legacy_owner_id(pg_kv_value(pool, "onboarding_owner_id").await?);
    let agent_count: i64 = sqlx::query_scalar("SELECT COUNT(*)::BIGINT FROM agents")
        .fetch_one(pool)
        .await
        .map_err(|error| format!("count postgres onboarding agents: {error}"))?;
    let rows = sqlx::query_as::<_, (String, Option<String>, Option<String>)>(
        "SELECT id, name, discord_channel_id FROM agents ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| format!("load postgres onboarding agents: {error}"))?;
    let agents = rows
        .into_iter()
        .map(|(agent_id, name, channel_id)| OnboardingAgent {
            agent_id,
            name,
            channel_id,
        })
        .collect::<Vec<_>>();

    let primary_provider = pg_kv_value(pool, "onboarding_provider").await?;
    let secondary_provider = pg_kv_value(pool, "onboarding_provider_provider_2").await?;

    let completed = has_bots && agent_count > 0;
    Ok(connection_status(
        completed,
        agent_count,
        agents,
        guild_id,
        owner_id,
        BotProviders {
            provider: primary_provider,
            provider2: secondary_provider,
        },
        crate::config::runtime_root().as_deref(),
    ))
}

fn connection_status(
    completed: bool,
    agent_count: i64,
    agents: Vec<OnboardingAgent>,
    guild_id: Option<String>,
    owner_id: Option<String>,
    bot_providers: BotProviders,
    runtime_root: Option<&std::path::Path>,
) -> OnboardingConnectionStatus {
    let completion_state =
        runtime_root.and_then(|root| load_onboarding_completion_state(root).ok().flatten());
    let draft_available = runtime_root.is_some_and(|root| onboarding_draft_path(root).is_file());
    OnboardingConnectionStatus {
        completed,
        agent_count,
        agents,
        guild_id,
        owner_id,
        bot_providers,
        bot_tokens: RedactedBotTokens::default(),
        draft_available,
        setup_mode: onboarding_setup_mode(completed),
        resume_state: onboarding_resume_state(draft_available, completion_state.as_ref()),
        completion_state: onboarding_completion_state_value(completion_state.as_ref()),
        partial_apply: completion_state
            .as_ref()
            .is_some_and(|state| state.partial_apply),
        retry_recommended: completion_state
            .as_ref()
            .is_some_and(|state| state.retry_recommended),
        rerun_policy: onboarding_rerun_policy_value(OnboardingRerunPolicy::ReuseExisting, false),
    }
}

fn status_config() -> Result<OnboardingConnectionStatus, String> {
    let runtime_root = crate::config::runtime_root();
    let config = match runtime_root.as_ref() {
        Some(root) => load_onboarding_config(root)?,
        None => crate::config::Config::default(),
    };
    let agent_count = config.agents.len() as i64;
    let agents = config
        .agents
        .iter()
        .map(|agent| {
            let channel_id = agent.channels.iter().find_map(|(_, channel)| {
                channel
                    .channel_id()
                    .or_else(|| channel.channel_name())
                    .or_else(|| channel.target())
            });
            OnboardingAgent {
                agent_id: agent.id.clone(),
                name: Some(agent.name.clone()),
                channel_id,
            }
        })
        .collect();
    let completed = config.discord.guild_id.is_some() && agent_count > 0;
    let providers = BotProviders {
        provider: config
            .discord
            .provider_bot(false)
            .and_then(|(_, bot)| bot.provider.clone()),
        provider2: config
            .discord
            .provider_bot(true)
            .and_then(|(_, bot)| bot.provider.clone()),
    };
    Ok(connection_status(
        completed,
        agent_count,
        agents,
        config.discord.guild_id,
        config.discord.owner_id.map(|id| id.to_string()),
        providers,
        runtime_root.as_deref(),
    ))
}

/// GET /api/onboarding/draft
/// Returns the in-progress onboarding draft, distinct from completed setup summary.
pub async fn draft_get<R>(state: &AppState<R>) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let completed = if let Some(pool) = state.pg_pool_ref() {
        match onboarding_has_agents_pg(pool).await {
            Ok(completed) => completed,
            Err(error) => {
                return Err(AppError::internal(error));
            }
        }
    } else {
        {
            crate::config::runtime_root()
                .as_ref()
                .and_then(|root| load_onboarding_config(root).ok())
                .map(|config| config.discord.guild_id.is_some() && !config.agents.is_empty())
                .unwrap_or(false)
        }
    };

    let root = crate::config::runtime_root()
        .ok_or_else(|| AppError::internal("cannot determine runtime root"))?;

    let draft = load_onboarding_draft(&root)
        .map_err(AppError::internal)?
        .map(OnboardingDraft::redact_secrets);
    let completion_state = load_onboarding_completion_state(&root).map_err(AppError::internal)?;
    let available = draft.is_some();

    Ok((
        StatusCode::OK,
        Json(json!({
            "available": available,
            "completed": completed,
            "draft": draft,
            "setup_mode": onboarding_setup_mode(completed),
            "resume_state": onboarding_resume_state(available, completion_state.as_ref()),
            "completion_state": onboarding_completion_state_value(completion_state.as_ref()),
            "secret_policy": onboarding_draft_secret_policy_value(),
        })),
    ))
}

/// PUT /api/onboarding/draft
/// Persists the in-progress onboarding draft required to resume across browsers.
pub async fn draft_put(body: OnboardingDraft) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let root = crate::config::runtime_root()
        .ok_or_else(|| AppError::internal("cannot determine runtime root"))?;

    crate::runtime_layout::ensure_runtime_layout(&root).map_err(|error| {
        AppError::internal(format!("failed to prepare runtime layout: {error}"))
    })?;

    let draft = body.normalize().map_err(AppError::bad_request)?;
    let draft = draft.redact_secrets();

    save_onboarding_draft(&root, &draft).map_err(AppError::internal)?;

    Ok((
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "available": true,
            "draft": draft,
            "secret_policy": onboarding_draft_secret_policy_value(),
        })),
    ))
}

/// DELETE /api/onboarding/draft
/// Explicitly removes the in-progress onboarding draft.
pub async fn draft_delete() -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let root = crate::config::runtime_root()
        .ok_or_else(|| AppError::internal("cannot determine runtime root"))?;

    clear_onboarding_draft(&root).map_err(AppError::internal)?;

    Ok((
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "available": false,
            "secret_policy": onboarding_draft_secret_policy_value(),
        })),
    ))
}

// Discord token / channel discovery handlers moved to `channel` submodule.

#[derive(Debug, Deserialize, Clone)]
pub struct CompleteBody {
    pub token: String,
    pub announce_token: Option<String>,
    pub notify_token: Option<String>,
    pub provider_token_2: Option<String>,
    pub provider_provider_2: Option<String>,
    #[serde(default)]
    pub guild_id: String,
    #[serde(skip)]
    runtime_guild_id: Option<String>,
    pub owner_id: Option<String>,
    pub provider: Option<String>,
    pub channels: Vec<ChannelMapping>,
    pub template: Option<String>,
    pub rerun_policy: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct ChannelMapping {
    pub channel_id: String,
    pub channel_name: String,
    pub role_id: String,
    pub description: Option<String>,
    pub system_prompt: Option<String>,
    /// Category label from onboarding.default_categories, or a raw Discord ID.
    /// Omitted categories preserve uncategorized creation and name-based reuse.
    pub category: Option<String>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ChannelResolutionKind {
    ProvidedId,
    ExistingChannel,
    CreatedChannel,
    Checkpoint,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedChannelMapping {
    channel_id: String,
    channel_name: String,
    requested_channel_name: String,
    role_id: String,
    description: Option<String>,
    system_prompt: Option<String>,
    created: bool,
    resolution: ChannelResolutionKind,
}

enum_labels!(
    #[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum OnboardingRerunPolicy {
        ReuseExisting => "reuse_existing",
        ReplaceExisting => "replace_existing",
    }
    fn as_str(self) -> &'static str
);

impl OnboardingRerunPolicy {
    fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.map(str::trim).filter(|value| !value.is_empty()) {
            None | Some("reuse_existing") => Ok(Self::ReuseExisting),
            Some("replace_existing") => Ok(Self::ReplaceExisting),
            Some(other) => Err(format!("unsupported rerun_policy '{other}'")),
        }
    }
}

enum_labels!(
    #[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum OnboardingCompletionStage {
        ChannelsResolved => "channels_resolved",
        ArtifactsPersisted => "artifacts_persisted",
        Completed => "completed",
    }
    fn as_str(self) -> &'static str
);

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct OnboardingCompletionChannelState {
    role_id: String,
    requested_channel_name: String,
    channel_id: String,
    channel_name: String,
    created: bool,
    resolution: ChannelResolutionKind,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct OnboardingCompletionState {
    request_fingerprint: String,
    guild_id: String,
    provider: String,
    rerun_policy: String,
    stage: OnboardingCompletionStage,
    partial_apply: bool,
    retry_recommended: bool,
    updated_at_ms: i64,
    last_error: Option<String>,
    channels: Vec<OnboardingCompletionChannelState>,
}

#[derive(Debug, Clone)]
struct CompleteExecutionOptions {
    discord_api_base: String,
    fail_after_stage: Option<OnboardingCompletionStage>,
}

impl Default for CompleteExecutionOptions {
    fn default() -> Self {
        Self {
            discord_api_base: DISCORD_API_BASE.to_string(),
            fail_after_stage: None,
        }
    }
}

fn is_discord_channel_id(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty() && trimmed.bytes().all(|byte| byte.is_ascii_digit())
}

fn normalized_channel_name(value: &str) -> Option<String> {
    let trimmed = value.trim().trim_start_matches('#').trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn desired_channel_name(mapping: &ChannelMapping) -> Result<String, String> {
    normalized_channel_name(&mapping.channel_name)
        .or_else(|| normalized_channel_name(&mapping.channel_id))
        .ok_or_else(|| format!("agent '{}' is missing a channel name", mapping.role_id))
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn onboarding_draft_path(runtime_root: &Path) -> PathBuf {
    crate::runtime_layout::config_dir(runtime_root).join("onboarding_draft.json")
}

fn load_json_with_quarantine<T: serde::de::DeserializeOwned>(
    path: &Path,
    label: &str,
    fallback_name: &str,
) -> Result<Option<T>, String> {
    if !path.is_file() {
        return Ok(None);
    }

    let content = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {label} {}: {e}", path.display()))?;
    match serde_json::from_str::<T>(&content) {
        Ok(value) => Ok(Some(value)),
        Err(error) => {
            let corrupt_path = path.with_file_name(format!(
                "{}.corrupt-{}",
                path.file_name()
                    .and_then(|value| value.to_str())
                    .unwrap_or(fallback_name),
                now_unix_ms()
            ));
            match std::fs::rename(path, &corrupt_path) {
                Ok(()) => tracing::warn!(
                    "ignored corrupt {label} {}; moved to {}: {}",
                    path.display(),
                    corrupt_path.display(),
                    error
                ),
                Err(rename_error) => tracing::warn!(
                    "ignored corrupt {label} {}; failed to move aside: {}; parse error: {}",
                    path.display(),
                    rename_error,
                    error
                ),
            }
            Ok(None)
        }
    }
}

fn save_json_atomic<T: serde::Serialize>(
    path: &Path,
    value: &T,
    label: &str,
    dir_label: &str,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {dir_label} dir {}: {e}", parent.display()))?;
    }
    let content = serde_json::to_string_pretty(value)
        .map_err(|e| format!("failed to serialize {label}: {e}"))?;
    crate::services::discord::runtime_store::atomic_write(path, &content)
        .map_err(|e| format!("failed to write {label} {}: {e}", path.display()))
}

fn load_onboarding_draft(runtime_root: &Path) -> Result<Option<OnboardingDraft>, String> {
    let path = onboarding_draft_path(runtime_root);
    let Some(mut draft) =
        load_json_with_quarantine::<OnboardingDraft>(&path, "onboarding draft", "draft")?
    else {
        return Ok(None);
    };
    draft.owner_id = sanitize_draft_owner_id(&draft.owner_id);
    Ok(Some(draft))
}

fn save_onboarding_draft(runtime_root: &Path, draft: &OnboardingDraft) -> Result<(), String> {
    let path = onboarding_draft_path(runtime_root);
    save_json_atomic(&path, draft, "onboarding draft", "draft")
}

fn clear_onboarding_draft(runtime_root: &Path) -> Result<(), String> {
    let path = onboarding_draft_path(runtime_root);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "failed to remove onboarding draft {}: {error}",
            path.display()
        )),
    }
}

fn onboarding_completion_state_path(runtime_root: &Path) -> PathBuf {
    crate::runtime_layout::config_dir(runtime_root).join("onboarding_completion_state.json")
}

fn load_onboarding_completion_state(
    runtime_root: &Path,
) -> Result<Option<OnboardingCompletionState>, String> {
    let path = onboarding_completion_state_path(runtime_root);
    load_json_with_quarantine(&path, "onboarding completion state", "state")
}

fn save_onboarding_completion_state(
    runtime_root: &Path,
    state: &OnboardingCompletionState,
) -> Result<(), String> {
    let path = onboarding_completion_state_path(runtime_root);
    save_json_atomic(
        &path,
        state,
        "onboarding completion state",
        "completion state",
    )
}

#[allow(clippy::too_many_arguments)]
fn build_onboarding_completion_state(
    request_fingerprint: &str,
    guild_id: &str,
    provider: &str,
    rerun_policy: OnboardingRerunPolicy,
    stage: OnboardingCompletionStage,
    partial_apply: bool,
    retry_recommended: bool,
    last_error: Option<String>,
    resolved_channels: &[ResolvedChannelMapping],
) -> OnboardingCompletionState {
    OnboardingCompletionState {
        request_fingerprint: request_fingerprint.to_string(),
        guild_id: guild_id.trim().to_string(),
        provider: provider.trim().to_string(),
        rerun_policy: rerun_policy.as_str().to_string(),
        stage,
        partial_apply,
        retry_recommended,
        updated_at_ms: now_unix_ms(),
        last_error,
        channels: resolved_channels
            .iter()
            .map(|mapping| OnboardingCompletionChannelState {
                role_id: mapping.role_id.clone(),
                requested_channel_name: mapping.requested_channel_name.clone(),
                channel_id: mapping.channel_id.clone(),
                channel_name: mapping.channel_name.clone(),
                created: mapping.created,
                resolution: mapping.resolution,
            })
            .collect(),
    }
}

fn onboarding_completion_state_value(
    completion_state: Option<&OnboardingCompletionState>,
) -> serde_json::Value {
    completion_state
        .and_then(|state| serde_json::to_value(state).ok())
        .unwrap_or(serde_json::Value::Null)
}

fn onboarding_rerun_policy_value(
    rerun_policy: OnboardingRerunPolicy,
    explicit: bool,
) -> serde_json::Value {
    json!({
        "applied": rerun_policy.as_str(),
        "explicit": explicit,
        "supported": ["reuse_existing", "replace_existing"],
    })
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct OnboardingCompleteResponse {
    ok: bool,
    provider: String,
    partial_apply: bool,
    retry_recommended: bool,
    completion_state: Option<OnboardingCompletionState>,
    rerun_policy: OnboardingCompletionPolicy,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    conflicts: Option<Vec<String>>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    agents_created: Option<usize>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    channels_created: Option<usize>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    checklist: Option<Vec<OnboardingCompletionChecklistItem>>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    artifacts: Option<OnboardingCompletionArtifacts>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
struct OnboardingCompletionPolicy {
    applied: OnboardingRerunPolicy,
    explicit: bool,
    supported: [OnboardingRerunPolicy; 2],
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
struct OnboardingCompletionChecklistItem {
    key: &'static str,
    ok: bool,
    label: &'static str,
    detail: String,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
struct OnboardingCompletionArtifacts {
    settings: serde_json::Value,
    channel_mappings: Vec<OnboardingCompletionChannelState>,
}

struct OnboardingCompletionDetails {
    agents_created: usize,
    channels_created: usize,
    checklist: Vec<OnboardingCompletionChecklistItem>,
    artifacts: OnboardingCompletionArtifacts,
}

type CompleteReply = (StatusCode, Box<OnboardingCompleteResponse>);

#[allow(clippy::too_many_arguments)]
fn completion_response(
    status: StatusCode,
    ok: bool,
    provider: &str,
    rerun_policy: OnboardingRerunPolicy,
    explicit_rerun_policy: bool,
    completion_state: Option<&OnboardingCompletionState>,
    error: Option<String>,
    conflicts: Vec<String>,
    details: Option<OnboardingCompletionDetails>,
) -> CompleteReply {
    let (agents_created, channels_created, checklist, artifacts) = match details {
        Some(details) => (
            Some(details.agents_created),
            Some(details.channels_created),
            Some(details.checklist),
            Some(details.artifacts),
        ),
        None => (None, None, None, None),
    };
    (
        status,
        Box::new(OnboardingCompleteResponse {
            ok,
            provider: provider.to_owned(),
            partial_apply: completion_state.is_some_and(|state| state.partial_apply),
            retry_recommended: completion_state.is_some_and(|state| state.retry_recommended),
            completion_state: completion_state.cloned(),
            rerun_policy: OnboardingCompletionPolicy {
                applied: rerun_policy,
                explicit: explicit_rerun_policy,
                supported: [
                    OnboardingRerunPolicy::ReuseExisting,
                    OnboardingRerunPolicy::ReplaceExisting,
                ],
            },
            error,
            conflicts: (!conflicts.is_empty()).then_some(conflicts),
            agents_created,
            channels_created,
            checklist,
            artifacts,
        }),
    )
}

fn normalized_optional_text(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_string())
}

fn requested_channel_fingerprint(body: &CompleteBody, provider: &str) -> Result<String, String> {
    let mut channels = body
        .channels
        .iter()
        .map(|mapping| {
            channel::validate_category(mapping)?;
            Ok(json!({
                "role_id": mapping.role_id.trim(),
                "channel_id": normalized_channel_name(&mapping.channel_id)
                    .unwrap_or_else(|| mapping.channel_id.trim().to_string()),
                "channel_name": desired_channel_name(mapping)?,
            }))
        })
        .collect::<Result<Vec<_>, String>>()?;

    channels.sort_by(|left, right| left.to_string().cmp(&right.to_string()));

    let mut payload = json!({
        "guild_id": body.guild_id.trim(),
        "provider": provider.trim(),
        "channels": channels,
    });
    channel::fingerprint_categories(&mut payload, &body.channels);
    let mut hasher = Sha256::new();
    hasher.update(payload.to_string().as_bytes());
    Ok(hex::encode(hasher.finalize()))
}

async fn discord_guild_channels_request<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    token: &str,
    api_base: &str,
    guild_id: &str,
    payload: Option<&serde_json::Value>,
    op_labels: (&str, &str, &str),
) -> Result<T, String> {
    let url = format!(
        "{}/guilds/{}/channels",
        api_base.trim_end_matches('/'),
        guild_id
    );
    let request = match payload {
        Some(body) => client.post(&url).json(body),
        None => client.get(&url),
    };
    let (send_op, status_op, parse_op) = op_labels;
    let resp = request
        .header("Authorization", format!("Bot {}", token))
        .send()
        .await
        .map_err(|e| format!("failed to {send_op}: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("Discord API {status} while {status_op}: {body}"));
    }

    resp.json::<T>()
        .await
        .map_err(|e| format!("failed to parse {parse_op}: {e}"))
}

async fn discord_list_guild_channels(
    client: &reqwest::Client,
    token: &str,
    api_base: &str,
    guild_id: &str,
) -> Result<Vec<serde_json::Value>, String> {
    discord_guild_channels_request(
        client,
        token,
        api_base,
        guild_id,
        None,
        ("fetch guild channels", "listing channels", "guild channels"),
    )
    .await
}

async fn discord_create_text_channel(
    client: &reqwest::Client,
    token: &str,
    api_base: &str,
    guild_id: &str,
    channel_name: &str,
    mapping: &ChannelMapping,
) -> Result<serde_json::Value, String> {
    let payload = channel::create_payload(channel_name, mapping);
    let send_op = format!("create channel '{channel_name}'");
    let status_op = format!("creating channel '{channel_name}'");
    let parse_op = format!("created channel '{channel_name}'");
    discord_guild_channels_request(
        client,
        token,
        api_base,
        guild_id,
        Some(&payload),
        (&send_op, &status_op, &parse_op),
    )
    .await
}

async fn resolve_channel_mapping(
    client: &reqwest::Client,
    token: &str,
    api_base: &str,
    guild_id: &str,
    mapping: &ChannelMapping,
    checkpoint: Option<&OnboardingCompletionChannelState>,
) -> Result<ResolvedChannelMapping, String> {
    let requested_name = desired_channel_name(mapping)?;

    if let Some(checkpoint) = checkpoint {
        return Ok(ResolvedChannelMapping {
            channel_id: checkpoint.channel_id.clone(),
            channel_name: checkpoint.channel_name.clone(),
            requested_channel_name: requested_name.clone(),
            role_id: mapping.role_id.clone(),
            description: mapping.description.clone(),
            system_prompt: mapping.system_prompt.clone(),
            created: checkpoint.created,
            resolution: ChannelResolutionKind::Checkpoint,
        });
    }

    if is_discord_channel_id(&mapping.channel_id) {
        return Ok(ResolvedChannelMapping {
            channel_id: mapping.channel_id.trim().to_string(),
            channel_name: requested_name.clone(),
            requested_channel_name: requested_name.clone(),
            role_id: mapping.role_id.clone(),
            description: mapping.description.clone(),
            system_prompt: mapping.system_prompt.clone(),
            created: false,
            resolution: ChannelResolutionKind::ProvidedId,
        });
    }

    let guild_id = guild_id.trim();
    if guild_id.is_empty() {
        return Err(format!(
            "cannot create channel '{}' without selecting a Discord server",
            requested_name
        ));
    }

    let existing = discord_list_guild_channels(client, token, api_base, guild_id)
        .await?
        .into_iter()
        .find(|channel| {
            channel.get("type").and_then(|value| value.as_i64()) == Some(0)
                && mapping.category.as_deref().is_none_or(|category| {
                    channel.get("parent_id").and_then(|value| value.as_str()) == Some(category)
                })
                && channel
                    .get("name")
                    .and_then(|value| value.as_str())
                    .map(|name| name == requested_name)
                    .unwrap_or(false)
        });

    if let Some(channel) = existing {
        let channel_id = channel
            .get("id")
            .and_then(|value| value.as_str())
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| format!("existing channel '{}' is missing an id", requested_name))?;
        let channel_name = channel
            .get("name")
            .and_then(|value| value.as_str())
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(&requested_name)
            .to_string();

        return Ok(ResolvedChannelMapping {
            channel_id: channel_id.to_string(),
            channel_name,
            requested_channel_name: requested_name.clone(),
            role_id: mapping.role_id.clone(),
            description: mapping.description.clone(),
            system_prompt: mapping.system_prompt.clone(),
            created: false,
            resolution: ChannelResolutionKind::ExistingChannel,
        });
    }

    let created =
        discord_create_text_channel(client, token, api_base, guild_id, &requested_name, mapping)
            .await?;

    let channel_id = created
        .get("id")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("created channel '{}' is missing an id", requested_name))?;
    let channel_name = created
        .get("name")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(&requested_name)
        .to_string();

    Ok(ResolvedChannelMapping {
        channel_id: channel_id.to_string(),
        channel_name,
        requested_channel_name: requested_name,
        role_id: mapping.role_id.clone(),
        description: mapping.description.clone(),
        system_prompt: mapping.system_prompt.clone(),
        created: true,
        resolution: ChannelResolutionKind::CreatedChannel,
    })
}

fn write_credential_token(
    runtime_root: &Path,
    bot_name: &str,
    token: Option<&str>,
) -> Result<(), String> {
    crate::runtime_layout::ensure_credential_layout(runtime_root)?;
    let credential_dir = crate::runtime_layout::credential_dir(runtime_root);
    std::fs::create_dir_all(&credential_dir).map_err(|e| e.to_string())?;
    let path = crate::runtime_layout::credential_token_path(runtime_root, bot_name);

    match token.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => crate::utils::secret_file::write_secret_file(&path, format!("{value}\n"))
            .map_err(|e| e.to_string()),
        None => {
            if path.exists() {
                std::fs::remove_file(path).map_err(|e| e.to_string())?;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod credential_token_permission_tests {
    use super::*;

    #[test]
    fn write_credential_token_creates_owner_only_secret_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(crate::runtime_layout::config_dir(root)).unwrap();

        write_credential_token(root, "announce", Some("announce-token")).unwrap();

        let token_path = crate::runtime_layout::credential_token_path(root, "announce");
        assert_eq!(
            std::fs::read_to_string(&token_path).unwrap(),
            "announce-token\n"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let credential_dir_mode =
                std::fs::metadata(crate::runtime_layout::credential_dir(root))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777;
            let token_mode = std::fs::metadata(&token_path).unwrap().permissions().mode() & 0o777;

            assert_eq!(credential_dir_mode, 0o700);
            assert_eq!(token_mode, 0o600);
        }
    }
}

fn onboarding_config_path(runtime_root: &Path) -> PathBuf {
    crate::config::config_path::config_path_in(runtime_root)
}

fn default_secondary_provider_bot(primary_provider: &str) -> &'static str {
    match primary_provider {
        "codex" => "claude",
        _ => "codex",
    }
}

#[cfg(test)]
mod secondary_command_provider_tests {
    use super::default_secondary_provider_bot;

    #[test]
    fn supported_primary_providers_have_stable_secondary_defaults() {
        let cases = [
            ("claude", "codex"),
            ("codex", "claude"),
            ("gemini", "codex"),
            ("unknown-provider", "codex"),
        ];

        for (primary, expected_secondary) in cases {
            assert_eq!(
                default_secondary_provider_bot(primary),
                expected_secondary,
                "unexpected default secondary provider for {primary}"
            );
        }
    }
}

fn write_agentdesk_discord_config(
    runtime_root: &Path,
    guild_id: &str,
    primary_token: &str,
    primary_provider: &str,
    secondary_token: Option<&str>,
    secondary_provider: Option<&str>,
    owner_id: Option<&str>,
) -> Result<(), String> {
    let config_path = onboarding_config_path(runtime_root);
    let mut config = if config_path.is_file() {
        crate::config::load_from_path(&config_path)
            .map_err(|e| format!("Failed to load config {}: {e}", config_path.display()))?
    } else {
        crate::config::Config::default()
    };

    config.discord.guild_id = Some(guild_id.trim().to_string());
    config.discord.owner_id = parse_owner_id(owner_id)?;

    config
        .discord
        .upsert_provider_bot(false, primary_token, primary_provider);

    match secondary_token
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(token) => {
            let provider = secondary_provider
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or(default_secondary_provider_bot(primary_provider));
            config.discord.upsert_provider_bot(true, token, provider);
        }
        None => {
            config.discord.bots.remove("provider_2");
            config.discord.bots.remove("command_2");
        }
    }

    crate::config::save_to_path(&config_path, &config)
        .map_err(|e| format!("Failed to write config {}: {e}", config_path.display()))
}

fn tilde_display_path(path: &Path) -> String {
    dirs::home_dir()
        .and_then(|home| {
            path.strip_prefix(&home)
                .ok()
                .map(|relative| format!("~/{}", relative.display()))
        })
        .unwrap_or_else(|| path.display().to_string())
}

fn channel_config_from_existing(
    current: Option<crate::config::AgentChannel>,
) -> crate::config::AgentChannelConfig {
    match current {
        Some(crate::config::AgentChannel::Detailed(config)) => *config,
        Some(crate::config::AgentChannel::Legacy(raw)) => {
            let mut config = crate::config::AgentChannelConfig::default();
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                if trimmed.parse::<u64>().is_ok() {
                    config.id = Some(trimmed.to_string());
                } else {
                    config.name = Some(trimmed.to_string());
                }
            }
            config
        }
        None => crate::config::AgentChannelConfig::default(),
    }
}

fn push_channel_alias(config: &mut crate::config::AgentChannelConfig, alias: String) {
    let trimmed = alias.trim();
    if trimmed.is_empty() || config.name.as_deref() == Some(trimmed) {
        return;
    }
    if !config.aliases.iter().any(|existing| existing == trimmed) {
        config.aliases.push(trimmed.to_string());
        config.aliases.sort();
        config.aliases.dedup();
    }
}

pub(super) fn load_onboarding_config(runtime_root: &Path) -> Result<crate::config::Config, String> {
    let config_path = onboarding_config_path(runtime_root);
    if config_path.is_file() {
        crate::config::load_from_path(&config_path)
            .map_err(|e| format!("Failed to load config {}: {e}", config_path.display()))
    } else {
        Ok(crate::config::Config::default())
    }
}

fn validate_unique_resolved_channels(
    resolved_channels: &[ResolvedChannelMapping],
) -> Result<(), String> {
    let mut seen_roles = std::collections::BTreeSet::new();
    let mut seen_channel_ids = std::collections::BTreeMap::new();

    for mapping in resolved_channels {
        if !seen_roles.insert(mapping.role_id.clone()) {
            return Err(format!(
                "duplicate onboarding agent id '{}' in completion payload",
                mapping.role_id
            ));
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

async fn collect_onboarding_conflicts_pg(
    pool: &sqlx::PgPool,
    runtime_root: &Path,
    provider: &str,
    resolved_channels: &[ResolvedChannelMapping],
    rerun_policy: OnboardingRerunPolicy,
) -> Result<Vec<String>, String> {
    validate_unique_resolved_channels(resolved_channels)?;

    let config = load_onboarding_config(runtime_root)?;

    let mut conflicts = Vec::new();

    for mapping in resolved_channels {
        let existing_agent = sqlx::query_as::<
            _,
            (
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
            ),
        >(
            "SELECT provider, discord_channel_id, description, system_prompt \
             FROM agents WHERE id = $1",
        )
        .bind(&mapping.role_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| format!("failed to query postgres agent {}: {e}", mapping.role_id))?;

        if let Some((
            existing_provider,
            existing_channel_id,
            existing_description,
            existing_prompt,
        )) = existing_agent
        {
            if rerun_policy == OnboardingRerunPolicy::ReuseExisting {
                if let Some(existing_channel_id) =
                    normalized_optional_text(existing_channel_id.as_deref())
                {
                    if existing_channel_id != mapping.channel_id {
                        conflicts.push(format!(
                            "agent '{}' already uses Discord channel '{}' in DB; rerun_policy=reuse_existing refuses to replace it with '{}'",
                            mapping.role_id, existing_channel_id, mapping.channel_id
                        ));
                    }
                }

                if let Some(existing_provider) =
                    normalized_optional_text(existing_provider.as_deref())
                {
                    if existing_provider != provider {
                        conflicts.push(format!(
                            "agent '{}' already uses provider '{}' in config DB state; rerun_policy=reuse_existing refuses to replace it with '{}'",
                            mapping.role_id, existing_provider, provider
                        ));
                    }
                }

                if let (Some(existing), Some(requested)) = (
                    normalized_optional_text(existing_description.as_deref()),
                    normalized_optional_text(mapping.description.as_deref()),
                ) {
                    if existing != requested {
                        conflicts.push(format!(
                            "agent '{}' already has a different description in DB; rerun_policy=reuse_existing refuses to overwrite it",
                            mapping.role_id
                        ));
                    }
                }

                if let (Some(existing), Some(requested)) = (
                    normalized_optional_text(existing_prompt.as_deref()),
                    normalized_optional_text(mapping.system_prompt.as_deref()),
                ) {
                    if existing != requested {
                        conflicts.push(format!(
                            "agent '{}' already has a different system prompt in DB; rerun_policy=reuse_existing refuses to overwrite it",
                            mapping.role_id
                        ));
                    }
                }
            }
        }

        let conflicting_db_channel_owner = sqlx::query_scalar::<_, String>(
            "SELECT id FROM agents WHERE discord_channel_id = $1 AND id != $2 LIMIT 1",
        )
        .bind(&mapping.channel_id)
        .bind(&mapping.role_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| {
            format!(
                "failed to check existing postgres DB channel owner {}: {e}",
                mapping.channel_id
            )
        })?;
        if let Some(other_agent_id) = conflicting_db_channel_owner {
            conflicts.push(format!(
                "Discord channel '{}' is already assigned to agent '{}' in DB",
                mapping.channel_id, other_agent_id
            ));
        }

        if let Some(agent) = config
            .agents
            .iter()
            .find(|agent| agent.id == mapping.role_id)
        {
            if rerun_policy == OnboardingRerunPolicy::ReuseExisting && agent.provider != provider {
                conflicts.push(format!(
                    "agent '{}' already uses provider '{}' in agentdesk.yaml; rerun_policy=reuse_existing refuses to replace it with '{}'",
                    mapping.role_id, agent.provider, provider
                ));
            }

            if rerun_policy == OnboardingRerunPolicy::ReuseExisting {
                if let Some(existing) = agent.channels.get(provider) {
                    let channel = channel_config_from_existing(Some(existing.clone()));
                    let existing_channel_id = channel.channel_id();
                    let existing_names = channel.all_names();
                    let same_channel_id =
                        existing_channel_id.as_deref() == Some(mapping.channel_id.as_str());
                    let same_channel_name = existing_names.iter().any(|name| {
                        name == &mapping.channel_name || name == &mapping.requested_channel_name
                    });
                    let conflicts_with_existing = if existing_channel_id.is_some() {
                        !same_channel_id
                    } else {
                        !existing_names.is_empty() && !same_channel_name
                    };
                    if conflicts_with_existing {
                        conflicts.push(format!(
                            "agent '{}' already maps to a different channel in agentdesk.yaml; rerun_policy=reuse_existing refuses to replace it",
                            mapping.role_id
                        ));
                    }
                }
            }
        }

        for agent in &config.agents {
            if agent.id == mapping.role_id {
                continue;
            }
            let Some(existing) = agent.channels.get(provider) else {
                continue;
            };
            let channel = channel_config_from_existing(Some(existing.clone()));
            let uses_same_target = channel.channel_id().as_deref()
                == Some(mapping.channel_id.as_str())
                || channel.all_names().iter().any(|name| {
                    name == &mapping.channel_name || name == &mapping.requested_channel_name
                });
            if uses_same_target {
                conflicts.push(format!(
                    "agent '{}' already owns channel '{}' in agentdesk.yaml",
                    agent.id, mapping.channel_id
                ));
            }
        }
    }

    Ok(conflicts)
}

fn write_agentdesk_channel_bindings(
    runtime_root: &Path,
    provider: &str,
    resolved_channels: &[ResolvedChannelMapping],
) -> Result<(), String> {
    let config_path = onboarding_config_path(runtime_root);
    let mut config = load_onboarding_config(runtime_root)?;
    for mapping in resolved_channels {
        let workspace = tilde_display_path(&runtime_root.join("workspaces").join(&mapping.role_id));
        let agent_index = if let Some(index) = config
            .agents
            .iter()
            .position(|agent| agent.id == mapping.role_id)
        {
            index
        } else {
            config.agents.push(crate::config::AgentDef {
                id: mapping.role_id.clone(),
                name: mapping.role_id.clone(),
                name_ko: None,
                provider: provider.to_string(),
                channels: crate::config::AgentChannels::default(),
                peer_keywords: Vec::new(),
                peer_directory: true,
                avatar_emoji: None,
                preferred_intake_node_labels: None,
                o_home: None,
                memory_group: None,
                claude: Default::default(),
            });
            config.agents.len() - 1
        };

        let agent = &mut config.agents[agent_index];
        agent.provider = provider.to_string();

        if crate::services::provider::ProviderKind::from_str(provider).is_none() {
            return Err(format!(
                "unsupported provider for onboarding yaml sync: {provider}"
            ));
        }

        let mut channel = channel_config_from_existing(agent.channels.get(provider).cloned());
        if let Some(existing_name) = channel
            .name
            .clone()
            .filter(|existing| existing != &mapping.channel_name)
        {
            push_channel_alias(&mut channel, existing_name);
        }
        channel.id = Some(mapping.channel_id.clone());
        channel.name = Some(mapping.channel_name.clone());
        channel.workspace = Some(workspace);
        channel.provider = Some(provider.to_string());
        agent.channels.insert(
            provider,
            crate::config::AgentChannel::Detailed(Box::new(channel)),
        );
    }

    crate::config::save_to_path(&config_path, &config)
        .map_err(|e| format!("Failed to write config {}: {e}", config_path.display()))
}

#[allow(clippy::too_many_arguments)]
fn verify_onboarding_settings_artifacts(
    runtime_root: &Path,
    primary_token: &str,
    primary_provider: &str,
    secondary_token: Option<&str>,
    secondary_provider: Option<&str>,
    guild_id: &str,
    owner_id: Option<&str>,
    announce_token: Option<&str>,
    notify_token: Option<&str>,
    resolved_channels: &[ResolvedChannelMapping],
) -> Result<serde_json::Value, String> {
    let config_path = onboarding_config_path(runtime_root);
    if !config_path.is_file() {
        return Err(format!(
            "onboarding config was not written at {}",
            config_path.display()
        ));
    }
    let config = crate::config::load_from_path(&config_path).map_err(|e| {
        format!(
            "failed to reload onboarding config {}: {e}",
            config_path.display()
        )
    })?;

    if config.discord.guild_id.as_deref() != Some(guild_id.trim()) {
        return Err(format!(
            "discord guild mismatch after onboarding: expected '{}' got {:?}",
            guild_id.trim(),
            config.discord.guild_id
        ));
    }
    let expected_owner_id = parse_owner_id(owner_id)?;
    if config.discord.owner_id != expected_owner_id {
        return Err(format!(
            "discord owner mismatch after onboarding: expected {:?} got {:?}",
            expected_owner_id, config.discord.owner_id
        ));
    }

    let provider_bot = config
        .discord
        .bots
        .get("provider")
        .ok_or_else(|| "missing provider bot config after onboarding".to_string())?;
    if provider_bot.token.as_deref() != Some(primary_token.trim()) {
        return Err("primary provider token was not persisted".to_string());
    }
    if provider_bot.provider.as_deref() != Some(primary_provider.trim()) {
        return Err("primary provider bot provider was not persisted".to_string());
    }

    match secondary_token
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(expected_token) => {
            let provider2 = config
                .discord
                .bots
                .get("provider_2")
                .ok_or_else(|| "missing provider_2 bot config after onboarding".to_string())?;
            let expected_provider = secondary_provider
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or(default_secondary_provider_bot(primary_provider));
            if provider2.token.as_deref() != Some(expected_token) {
                return Err("secondary provider token was not persisted".to_string());
            }
            if provider2.provider.as_deref() != Some(expected_provider) {
                return Err("secondary provider bot provider was not persisted".to_string());
            }
        }
        None => {
            if config.discord.bots.contains_key("provider_2") {
                return Err(
                    "unexpected provider_2 bot config remained after onboarding".to_string()
                );
            }
        }
    }

    for mapping in resolved_channels {
        let agent = config
            .agents
            .iter()
            .find(|agent| agent.id == mapping.role_id)
            .ok_or_else(|| format!("agent '{}' missing from onboarding config", mapping.role_id))?;
        if agent.provider != primary_provider {
            return Err(format!(
                "agent '{}' provider mismatch after onboarding: expected '{}' got '{}'",
                mapping.role_id, primary_provider, agent.provider
            ));
        }
        if crate::services::provider::ProviderKind::from_str(primary_provider).is_none() {
            return Err(format!(
                "unsupported provider '{}' in onboarding verification",
                primary_provider
            ));
        }
        let channel = channel_config_from_existing(agent.channels.get(primary_provider).cloned());
        if channel.id.as_deref() != Some(mapping.channel_id.as_str()) {
            return Err(format!(
                "agent '{}' channel id mismatch after onboarding",
                mapping.role_id
            ));
        }
        if channel.name.as_deref() != Some(mapping.channel_name.as_str()) {
            return Err(format!(
                "agent '{}' channel name mismatch after onboarding",
                mapping.role_id
            ));
        }
    }

    let workspace_root = runtime_root.join("workspaces");
    for mapping in resolved_channels {
        let workspace = workspace_root.join(&mapping.role_id);
        if !workspace.is_dir() {
            return Err(format!(
                "workspace for agent '{}' missing at {}",
                mapping.role_id,
                workspace.display()
            ));
        }
    }

    let announce_path = crate::runtime_layout::credential_token_path(runtime_root, "announce");
    match announce_token
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(_) if !announce_path.is_file() => {
            return Err(format!(
                "announce credential missing at {}",
                announce_path.display()
            ));
        }
        None if announce_path.exists() => {
            return Err(format!(
                "announce credential should have been removed at {}",
                announce_path.display()
            ));
        }
        _ => {}
    }

    let notify_path = crate::runtime_layout::credential_token_path(runtime_root, "notify");
    match notify_token
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(_) if !notify_path.is_file() => {
            return Err(format!(
                "notify credential missing at {}",
                notify_path.display()
            ));
        }
        None if notify_path.exists() => {
            return Err(format!(
                "notify credential should have been removed at {}",
                notify_path.display()
            ));
        }
        _ => {}
    }

    Ok(json!({
        "config_path": config_path.display().to_string(),
        "workspace_root": workspace_root.display().to_string(),
        "workspace_count": resolved_channels.len(),
        "announce_credential_path": announce_path.display().to_string(),
        "notify_credential_path": notify_path.display().to_string(),
    }))
}

const ONBOARDING_PLAINTEXT_TOKEN_KEYS: [&str; 5] = [
    "onboarding_bot_token",
    "onboarding_announce_token",
    "onboarding_notify_token",
    "onboarding_provider_token_2",
    "onboarding_command_token_2",
];

async fn persist_onboarding_pg(
    pool: &sqlx::PgPool,
    body: &CompleteBody,
    provider: &str,
    resolved_channels: &[ResolvedChannelMapping],
) -> Result<(), String> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|error| format!("failed to start postgres onboarding transaction: {error}"))?;

    // Bot tokens live in the runtime config and credential files, never in kv_meta.
    sqlx::query("DELETE FROM kv_meta WHERE key = ANY($1)")
        .bind(&ONBOARDING_PLAINTEXT_TOKEN_KEYS[..])
        .execute(&mut *tx)
        .await
        .map_err(|error| format!("failed to clear postgres onboarding token keys: {error}"))?;

    for (key, value) in [
        ("onboarding_command_provider_2", None),
        ("onboarding_guild_id", Some(body.guild_id.trim())),
        ("onboarding_provider", Some(provider)),
        (
            "onboarding_owner_id",
            body.owner_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty()),
        ),
        (
            "onboarding_provider_provider_2",
            body.provider_provider_2
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty()),
        ),
        ("onboarding_complete", Some("true")),
    ] {
        match value {
            Some(value) => {
                sqlx::query(
                    "INSERT INTO kv_meta (key, value)
                     VALUES ($1, $2)
                     ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, expires_at = NULL",
                )
                .bind(key)
                .bind(value)
                .execute(&mut *tx)
                .await
                .map_err(|error| format!("failed to persist postgres kv_meta {key}: {error}"))?;
            }
            None => {
                sqlx::query("DELETE FROM kv_meta WHERE key = $1")
                    .bind(key)
                    .execute(&mut *tx)
                    .await
                    .map_err(|error| format!("failed to clear postgres kv_meta {key}: {error}"))?;
            }
        }
    }

    for mapping in resolved_channels {
        sqlx::query(
            "INSERT INTO agents (id, name, provider, discord_channel_id, description, system_prompt, status)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (id) DO UPDATE SET
               name = COALESCE(EXCLUDED.name, agents.name),
               provider = COALESCE(EXCLUDED.provider, agents.provider),
               discord_channel_id = EXCLUDED.discord_channel_id,
               description = COALESCE(EXCLUDED.description, agents.description),
               system_prompt = COALESCE(EXCLUDED.system_prompt, agents.system_prompt),
               updated_at = NOW()",
        )
        .bind(&mapping.role_id)
        .bind(&mapping.role_id)
        .bind(provider)
        .bind(&mapping.channel_id)
        .bind(&mapping.description)
        .bind(&mapping.system_prompt)
        .bind(ONBOARDING_NEW_AGENT_STATUS)
        .execute(&mut *tx)
        .await
        .map_err(|error| format!("failed to upsert postgres agent {}: {error}", mapping.role_id))?;
    }

    tx.commit()
        .await
        .map_err(|error| format!("failed to commit postgres onboarding transaction: {error}"))
}

/// POST /api/onboarding/complete
/// Saves onboarding configuration and sets up agents.
pub async fn complete<R>(
    state: &AppState<R>,
    body: CompleteBody,
) -> (StatusCode, Json<Box<OnboardingCompleteResponse>>) {
    let (status, response) =
        complete_response_with_options(state, &body, &CompleteExecutionOptions::default()).await;
    (status, Json(response))
}

/// Shared error context threaded into every phase helper so that an early
/// return can rebuild the exact same `completion_response` the monolithic
/// implementation produced. Holds the request-derived metadata that is
/// constant once the request has been validated.
struct CompleteErrorContext<'a> {
    provider: &'a str,
    rerun_policy: OnboardingRerunPolicy,
    explicit_rerun_policy: bool,
}

impl<'a> CompleteErrorContext<'a> {
    fn error(
        &self,
        status: StatusCode,
        completion_state: Option<&OnboardingCompletionState>,
        error: Option<String>,
        conflicts: Vec<String>,
    ) -> CompleteReply {
        completion_response(
            status,
            false,
            self.provider,
            self.rerun_policy,
            self.explicit_rerun_policy,
            completion_state,
            error,
            conflicts,
            None,
        )
    }
}

/// Records `error` on the completion state, best-effort persists it, and returns
/// the matching INTERNAL_SERVER_ERROR response. Mirrors the repeated
/// "set last_error + save + respond" tail used throughout the persistence phase.
fn fail_and_persist_completion_state(
    ctx: &CompleteErrorContext<'_>,
    root: &Path,
    completion_state: &mut OnboardingCompletionState,
    error: String,
) -> CompleteReply {
    completion_state.last_error = Some(error);
    let _ = save_onboarding_completion_state(root, completion_state);
    ctx.error(
        StatusCode::INTERNAL_SERVER_ERROR,
        Some(completion_state),
        completion_state.last_error.clone(),
        Vec::new(),
    )
}

/// Validates the request payload and parses the request-derived metadata.
/// Returns the rerun policy, whether it was explicitly supplied, and the
/// channel fingerprint, or a ready-to-return BAD_REQUEST response. Pure: no
/// filesystem or network side effects.
fn validate_complete_request(
    body: &CompleteBody,
    provider: &str,
) -> Result<(OnboardingRerunPolicy, bool, String), CompleteReply> {
    let bad_request = |rerun_policy, explicit, error: String| {
        completion_response(
            StatusCode::BAD_REQUEST,
            false,
            provider,
            rerun_policy,
            explicit,
            None,
            Some(error),
            Vec::new(),
            None,
        )
    };

    if body.guild_id.trim().is_empty() {
        return Err(bad_request(
            OnboardingRerunPolicy::ReuseExisting,
            false,
            "guild_id is required for onboarding completion".to_string(),
        ));
    }
    if let Err(error) = parse_owner_id(body.owner_id.as_deref()) {
        return Err(bad_request(
            OnboardingRerunPolicy::ReuseExisting,
            false,
            error,
        ));
    }
    let explicit_rerun_policy = body
        .rerun_policy
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_some();
    let rerun_policy = match OnboardingRerunPolicy::parse(body.rerun_policy.as_deref()) {
        Ok(policy) => policy,
        Err(error) => {
            return Err(bad_request(
                OnboardingRerunPolicy::ReuseExisting,
                explicit_rerun_policy,
                error,
            ));
        }
    };
    if crate::domain::provider::retired_provider_id(provider).is_some() {
        return Err(bad_request(
            rerun_policy,
            explicit_rerun_policy,
            format!("provider {provider:?} is retired; select a supported provider"),
        ));
    }
    for mapping in &body.channels {
        if let Err(error) = crate::utils::input_validation::validate_agent_id(&mapping.role_id) {
            return Err(bad_request(
                rerun_policy,
                explicit_rerun_policy,
                error.to_string(),
            ));
        }
    }
    let request_fingerprint = match requested_channel_fingerprint(body, provider) {
        Ok(fingerprint) => fingerprint,
        Err(error) => {
            return Err(bad_request(rerun_policy, explicit_rerun_policy, error));
        }
    };
    Ok((rerun_policy, explicit_rerun_policy, request_fingerprint))
}

/// Resolves the runtime root and ensures the runtime layout exists. Returns the
/// root path or a ready-to-return INTERNAL_SERVER_ERROR response.
fn prepare_complete_runtime_root(ctx: &CompleteErrorContext<'_>) -> Result<PathBuf, CompleteReply> {
    let Some(root) = crate::config::runtime_root() else {
        return Err(ctx.error(
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
            Some("cannot determine runtime root".to_string()),
            Vec::new(),
        ));
    };
    if let Err(error) = crate::runtime_layout::ensure_runtime_layout(&root) {
        return Err(ctx.error(
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
            Some(format!("failed to prepare runtime layout: {error}")),
            Vec::new(),
        ));
    }
    Ok(root)
}

/// Loads any existing completion state and guards against a partial apply that
/// targets a different channel plan. Returns the loaded state or a
/// ready-to-return error response.
fn load_existing_completion_for_request(
    ctx: &CompleteErrorContext<'_>,
    root: &Path,
    request_fingerprint: &str,
) -> Result<Option<OnboardingCompletionState>, CompleteReply> {
    let existing_completion_state = match load_onboarding_completion_state(root) {
        Ok(state) => state,
        Err(error) => {
            return Err(ctx.error(
                StatusCode::INTERNAL_SERVER_ERROR,
                None,
                Some(error),
                Vec::new(),
            ));
        }
    };

    if let Some(existing_state) = existing_completion_state
        .as_ref()
        .filter(|state| state.partial_apply && state.request_fingerprint != request_fingerprint)
    {
        return Err(ctx.error(
            StatusCode::CONFLICT,
            Some(existing_state),
            Some(
                "an incomplete onboarding attempt exists for a different channel plan; retry the same payload or reset the previous partial apply before changing channel mappings".to_string(),
            ),
            Vec::new(),
        ));
    }

    Ok(existing_completion_state)
}

/// Resolves every requested channel mapping (reusing checkpoints where possible)
/// and validates that the resolved channels are unique. Returns the resolved
/// channels or a ready-to-return BAD_REQUEST response.
async fn resolve_complete_channels(
    ctx: &CompleteErrorContext<'_>,
    body: &CompleteBody,
    options: &CompleteExecutionOptions,
    discord_token: &str,
    existing_completion_state: Option<&OnboardingCompletionState>,
    checkpoint_state: Option<&OnboardingCompletionState>,
) -> Result<Vec<ResolvedChannelMapping>, CompleteReply> {
    let client = reqwest::Client::new();
    let mut resolved_channels = Vec::with_capacity(body.channels.len());
    for mapping in &body.channels {
        let checkpoint = checkpoint_state.and_then(|state| {
            let requested_name = desired_channel_name(mapping).ok()?;
            state.channels.iter().find(|channel| {
                channel.role_id == mapping.role_id
                    && channel.requested_channel_name == requested_name
            })
        });
        let resolved = match resolve_channel_mapping(
            &client,
            discord_token,
            &options.discord_api_base,
            &body.guild_id,
            mapping,
            checkpoint,
        )
        .await
        {
            Ok(resolved) => resolved,
            Err(error) => {
                return Err(ctx.error(
                    StatusCode::BAD_REQUEST,
                    existing_completion_state,
                    Some(format!(
                        "failed to resolve channel for agent '{}': {}",
                        mapping.role_id, error
                    )),
                    Vec::new(),
                ));
            }
        };
        resolved_channels.push(resolved);
    }

    if let Err(error) = validate_unique_resolved_channels(&resolved_channels) {
        return Err(ctx.error(
            StatusCode::BAD_REQUEST,
            existing_completion_state,
            Some(error),
            Vec::new(),
        ));
    }

    Ok(resolved_channels)
}

fn persist_complete_filesystem_artifacts(
    ctx: &CompleteErrorContext<'_>,
    root: &Path,
    body: &CompleteBody,
    provider: &str,
    resolved_channels: &[ResolvedChannelMapping],
    completion_state: &mut OnboardingCompletionState,
) -> Result<serde_json::Value, CompleteReply> {
    let config_dir = crate::runtime_layout::config_dir(root);
    if let Err(error) = std::fs::create_dir_all(&config_dir) {
        return Err(fail_and_persist_completion_state(
            ctx,
            root,
            completion_state,
            format!(
                "failed to create config dir {}: {error}",
                config_dir.display()
            ),
        ));
    }

    let workspaces_dir = root.join("workspaces");
    if let Err(error) = std::fs::create_dir_all(&workspaces_dir) {
        return Err(fail_and_persist_completion_state(
            ctx,
            root,
            completion_state,
            format!(
                "failed to create workspaces dir {}: {error}",
                workspaces_dir.display()
            ),
        ));
    }
    for mapping in resolved_channels {
        let ws_dir = workspaces_dir.join(&mapping.role_id);
        if let Err(error) = std::fs::create_dir_all(&ws_dir) {
            return Err(fail_and_persist_completion_state(
                ctx,
                root,
                completion_state,
                format!("failed to create workspace {}: {error}", ws_dir.display()),
            ));
        }
    }

    if let Err(error) = write_agentdesk_channel_bindings(root, provider, resolved_channels) {
        return Err(fail_and_persist_completion_state(
            ctx,
            root,
            completion_state,
            format!("failed to write agentdesk.yaml: {error}"),
        ));
    }

    if let Err(error) = write_agentdesk_discord_config(
        root,
        channel::runtime_guild_id(body),
        &body.token,
        provider,
        body.provider_token_2.as_deref(),
        body.provider_provider_2.as_deref(),
        body.owner_id.as_deref(),
    ) {
        return Err(fail_and_persist_completion_state(
            ctx,
            root,
            completion_state,
            format!("failed to write agentdesk.yaml discord config: {error}"),
        ));
    }

    if let Err(error) = write_credential_token(root, "announce", body.announce_token.as_deref()) {
        return Err(fail_and_persist_completion_state(
            ctx,
            root,
            completion_state,
            format!("failed to write announce credential: {error}"),
        ));
    }

    if let Err(error) = write_credential_token(root, "notify", body.notify_token.as_deref()) {
        return Err(fail_and_persist_completion_state(
            ctx,
            root,
            completion_state,
            format!("failed to write notify credential: {error}"),
        ));
    }

    let settings_report = match verify_onboarding_settings_artifacts(
        root,
        &body.token,
        provider,
        body.provider_token_2.as_deref(),
        body.provider_provider_2.as_deref(),
        channel::runtime_guild_id(body),
        body.owner_id.as_deref(),
        body.announce_token.as_deref(),
        body.notify_token.as_deref(),
        resolved_channels,
    ) {
        Ok(report) => report,
        Err(error) => {
            return Err(fail_and_persist_completion_state(
                ctx,
                root,
                completion_state,
                format!("onboarding settings verification failed: {error}"),
            ));
        }
    };

    Ok(settings_report)
}

async fn complete_response_with_options<R>(
    state: &AppState<R>,
    body: &CompleteBody,
    options: &CompleteExecutionOptions,
) -> CompleteReply {
    let mut body = channel::apply_runtime_config_defaults(state, body);
    for mapping in &mut body.channels {
        mapping.role_id = mapping.role_id.trim().to_string();
    }
    let body = &body;
    let provider = body.provider.as_deref().unwrap_or("claude");

    let (rerun_policy, explicit_rerun_policy, request_fingerprint) =
        match validate_complete_request(body, provider) {
            Ok(parsed) => parsed,
            Err(response) => return response,
        };
    let ctx = CompleteErrorContext {
        provider,
        rerun_policy,
        explicit_rerun_policy,
    };

    let discord_token = body
        .announce_token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(body.token.as_str());

    let root = match prepare_complete_runtime_root(&ctx) {
        Ok(root) => root,
        Err(response) => return response,
    };

    let existing_completion_state =
        match load_existing_completion_for_request(&ctx, &root, &request_fingerprint) {
            Ok(state) => state,
            Err(response) => return response,
        };

    let checkpoint_state = existing_completion_state
        .as_ref()
        .filter(|state| state.request_fingerprint == request_fingerprint);

    let resolved_channels = match resolve_complete_channels(
        &ctx,
        body,
        options,
        discord_token,
        existing_completion_state.as_ref(),
        checkpoint_state,
    )
    .await
    {
        Ok(resolved) => resolved,
        Err(response) => return response,
    };

    let channels_created = resolved_channels
        .iter()
        .filter(|mapping| mapping.resolution == ChannelResolutionKind::CreatedChannel)
        .count();
    let checkpoint_reused = resolved_channels
        .iter()
        .filter(|mapping| mapping.resolution == ChannelResolutionKind::Checkpoint)
        .count();
    let has_partial_apply = channels_created > 0
        || checkpoint_state
            .map(|state| state.partial_apply)
            .unwrap_or(false);

    let checkpoint_stage = |stage: OnboardingCompletionStage,
                            partial_apply: bool,
                            check_failpoint: bool|
     -> Result<OnboardingCompletionState, CompleteReply> {
        let mut state = build_onboarding_completion_state(
            &request_fingerprint,
            &body.guild_id,
            provider,
            rerun_policy,
            stage,
            partial_apply,
            partial_apply,
            None,
            &resolved_channels,
        );
        if let Err(error) = save_onboarding_completion_state(&root, &state) {
            return Err(ctx.error(
                StatusCode::INTERNAL_SERVER_ERROR,
                Some(&state),
                Some(error),
                Vec::new(),
            ));
        }
        if check_failpoint && options.fail_after_stage == Some(stage) {
            let error = format!("test failpoint triggered after stage {}", stage.as_str());
            state.last_error = Some(error.clone());
            state.retry_recommended = true;
            if let Err(save_error) = save_onboarding_completion_state(&root, &state) {
                return Err(ctx.error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Some(&state),
                    Some(format!(
                        "{error}; additionally failed to persist completion state: {save_error}"
                    )),
                    Vec::new(),
                ));
            }
            return Err(ctx.error(
                StatusCode::INTERNAL_SERVER_ERROR,
                Some(&state),
                Some(error),
                Vec::new(),
            ));
        }
        Ok(state)
    };

    let mut completion_state = match checkpoint_stage(
        OnboardingCompletionStage::ChannelsResolved,
        has_partial_apply,
        true,
    ) {
        Ok(state) => state,
        Err(response) => return response,
    };

    let conflicts = if let Some(pool) = state.pg_pool_ref() {
        collect_onboarding_conflicts_pg(pool, &root, provider, &resolved_channels, rerun_policy)
            .await
    } else {
        Err("Postgres pool is required to check onboarding database conflicts".to_string())
    };

    let conflicts = match conflicts {
        Ok(conflicts) => conflicts,
        Err(error) => {
            completion_state.last_error = Some(error.clone());
            let _ = save_onboarding_completion_state(&root, &completion_state);
            return ctx.error(
                StatusCode::INTERNAL_SERVER_ERROR,
                Some(&completion_state),
                Some(error),
                Vec::new(),
            );
        }
    };
    if !conflicts.is_empty() {
        let error = "onboarding rerun would overwrite existing agent/channel bindings; re-run with rerun_policy=replace_existing only if you intend to replace them".to_string();
        completion_state.last_error = Some(error.clone());
        completion_state.retry_recommended = false;
        let _ = save_onboarding_completion_state(&root, &completion_state);
        return ctx.error(
            StatusCode::CONFLICT,
            Some(&completion_state),
            Some(error),
            conflicts,
        );
    }

    let settings_report = match persist_complete_filesystem_artifacts(
        &ctx,
        &root,
        body,
        provider,
        &resolved_channels,
        &mut completion_state,
    ) {
        Ok(reports) => reports,
        Err(response) => return response,
    };

    completion_state =
        match checkpoint_stage(OnboardingCompletionStage::ArtifactsPersisted, true, true) {
            Ok(state) => state,
            Err(response) => return response,
        };

    if let Some(pool) = state.pg_pool_ref() {
        if let Err(error) = persist_onboarding_pg(pool, body, provider, &resolved_channels).await {
            return fail_and_persist_completion_state(&ctx, &root, &mut completion_state, error);
        }
    } else {
        return fail_and_persist_completion_state(
            &ctx,
            &root,
            &mut completion_state,
            "Postgres pool is required to persist onboarding state".to_string(),
        );
    }

    completion_state = match checkpoint_stage(OnboardingCompletionStage::Completed, false, false) {
        Ok(state) => state,
        Err(response) => return response,
    };
    if let Err(error) = clear_onboarding_draft(&root) {
        tracing::warn!("failed to clear onboarding draft after completion: {error}");
    }

    let checklist = vec![
        OnboardingCompletionChecklistItem {
            key: "channels",
            ok: true,
            label: "Discord channels ready",
            detail: format!(
                "{} channel mappings resolved ({} created, {} reused, {} checkpointed)",
                resolved_channels.len(),
                channels_created,
                resolved_channels
                    .len()
                    .saturating_sub(channels_created + checkpoint_reused),
                checkpoint_reused,
            ),
        },
        OnboardingCompletionChecklistItem {
            key: "settings",
            ok: true,
            label: "Settings persisted",
            detail: format!(
                "agentdesk config, credentials, and {} workspaces verified",
                resolved_channels.len()
            ),
        },
    ];

    let details = OnboardingCompletionDetails {
        agents_created: resolved_channels.len(),
        channels_created,
        checklist,
        artifacts: OnboardingCompletionArtifacts {
            settings: settings_report,
            channel_mappings: completion_state.channels.clone(),
        },
    };

    completion_response(
        StatusCode::OK,
        true,
        provider,
        rerun_policy,
        explicit_rerun_policy,
        Some(&completion_state),
        None,
        Vec::new(),
        Some(details),
    )
}

#[cfg(test)]
mod input_validation_tests {
    use super::*;

    fn request(id: &str) -> CompleteBody {
        serde_json::from_value(json!({
            "token": "fixture",
            "guild_id": "123",
            "channels": [{"channel_id": "456", "channel_name": "test", "role_id": id}]
        }))
        .unwrap()
    }

    #[test]
    fn onboarding_rejects_unsafe_workspace_agent_ids_before_effects() {
        for id in [
            "",
            ".",
            "..",
            "../bad",
            "a/b",
            "a\\b",
            "a.b",
            "a b",
            "요리사",
        ] {
            assert!(
                validate_complete_request(&request(id), "claude").is_err(),
                "{id:?}"
            );
        }
    }

    #[test]
    fn onboarding_preserves_existing_agent_id_formats() {
        for id in ["project-agentdesk", "agent_2", "GPT-6_1", "123", "-", "_"] {
            assert!(
                validate_complete_request(&request(id), "claude").is_ok(),
                "{id}"
            );
        }
    }
}

#[cfg(test)]
mod canonical_status_tests {
    mod migration_value_pg_tests;
}

// Provider check + AI prompt generation handlers moved to `provider` submodule.

#[cfg(test)]
mod role_map_retirement_tests {
    use super::*;

    #[test]
    fn completion_persists_yaml_without_role_map_and_ignores_leftovers() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let config = crate::config::Config::default();
        let path = onboarding_config_path(root.path());
        crate::config::test_env::assert_test_config_write_within_root(root.path(), &path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        crate::config::save_to_path(&path, &config).unwrap();
        let body: CompleteBody = serde_json::from_value(json!({
            "token": "onboarding-fixture-token", "guild_id": "73490000", "channels": []
        }))
        .unwrap();
        let channels = vec![ResolvedChannelMapping {
            channel_id: "73490001".into(),
            channel_name: "yaml-agent".into(),
            requested_channel_name: "yaml-agent".into(),
            role_id: "yaml-agent".into(),
            description: None,
            system_prompt: None,
            created: false,
            resolution: ChannelResolutionKind::ProvidedId,
        }];
        let ctx = CompleteErrorContext {
            provider: "codex",
            rerun_policy: OnboardingRerunPolicy::ReuseExisting,
            explicit_rerun_policy: false,
        };
        let mut completion = build_onboarding_completion_state(
            "fixture",
            &body.guild_id,
            "codex",
            OnboardingRerunPolicy::ReuseExisting,
            OnboardingCompletionStage::ChannelsResolved,
            false,
            false,
            None,
            &channels,
        );
        let legacy = root.path().join("config/role_map.json");
        let report = persist_complete_filesystem_artifacts(
            &ctx,
            root.path(),
            &body,
            "codex",
            &channels,
            &mut completion,
        )
        .map_err(|(status, _)| status)
        .unwrap();
        assert!(!legacy.exists(), "onboarding recreated the retired file");
        assert!(report.get("role_map_path").is_none());
        assert_eq!(report["workspace_count"], 1);
        let saved = crate::config::load_from_path(&path).unwrap();
        assert_eq!(saved.agents[0].id, "yaml-agent");
        assert_eq!(
            channel_config_from_existing(saved.agents[0].channels.get("codex").cloned())
                .id
                .as_deref(),
            Some("73490001")
        );
        std::fs::write(&legacy, "invalid JSON must stay untouched").unwrap();
        let report = persist_complete_filesystem_artifacts(
            &ctx,
            root.path(),
            &body,
            "codex",
            &channels,
            &mut completion,
        )
        .map_err(|(status, _)| status)
        .unwrap();
        assert!(report.get("role_map_path").is_none());
        assert_eq!(
            std::fs::read_to_string(&legacy).unwrap(),
            "invalid JSON must stay untouched"
        );
    }
    #[test]
    fn completion_preserves_inherited_external_config_bytes() {
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let sentinel = outside.path().join("sentinel.yaml");
        std::fs::write(&sentinel, b"server: {}\n").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "services::onboarding::role_map_retirement_tests::completion_persists_yaml_without_role_map_and_ignores_leftovers",
                "--exact",
            ])
            .env("AGENTDESK_ROOT_DIR", root.path())
            .env("AGENTDESK_CONFIG", &sentinel)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "onboarding child failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .contains("test result: ok. 1 passed; 0 failed; 0 ignored;")
        );
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"server: {}\n");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn yaml_conflicts_remain_when_legacy_json_is_invalid_pg() {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        crate::config::test_env::write_bindings_for_test(
            root.path(),
            json!([{"id":"yaml-agent","name":"YAML Agent","provider":"codex","channels":{"codex":{"id":"73490002","name":"old-channel"}}}]),
        );
        std::fs::write(
            root.path().join("config/role_map.json"),
            "invalid legacy JSON",
        )
        .unwrap();
        let channels = vec![ResolvedChannelMapping {
            channel_id: "73490001".into(),
            channel_name: "new-channel".into(),
            requested_channel_name: "new-channel".into(),
            role_id: "yaml-agent".into(),
            description: None,
            system_prompt: None,
            created: false,
            resolution: ChannelResolutionKind::ProvidedId,
        }];
        let conflicts = collect_onboarding_conflicts_pg(
            &pool,
            root.path(),
            "codex",
            &channels,
            OnboardingRerunPolicy::ReuseExisting,
        )
        .await
        .unwrap();
        assert_eq!(conflicts.len(), 1);
        assert!(conflicts[0].contains("already maps to a different channel in agentdesk.yaml"));
        assert!(
            collect_onboarding_conflicts_pg(
                &pool,
                root.path(),
                "codex",
                &channels,
                OnboardingRerunPolicy::ReplaceExisting
            )
            .await
            .unwrap()
            .is_empty()
        );
        pool.close().await;
        fixture.drop().await;
    }
}

#[cfg(test)]
mod local_helper_tests {
    use super::*;
    use axum::{Router, extract::Request, response::IntoResponse, routing::get};

    #[test]
    fn corrupt_json_files_are_quarantined_and_valid_saves_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let draft_path = onboarding_draft_path(root);
        std::fs::create_dir_all(draft_path.parent().unwrap()).unwrap();
        std::fs::write(&draft_path, "{invalid draft json").unwrap();

        assert_eq!(load_onboarding_draft(root).unwrap(), None);
        assert!(!draft_path.exists());
        let corrupt_drafts: Vec<_> = std::fs::read_dir(draft_path.parent().unwrap())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("onboarding_draft.json.corrupt-")
            })
            .collect();
        assert_eq!(corrupt_drafts.len(), 1);

        let draft = OnboardingDraft {
            owner_id: "not-a-discord-id".to_string(),
            step: 3,
            ..OnboardingDraft::default()
        };
        save_onboarding_draft(root, &draft).unwrap();
        let loaded_draft = load_onboarding_draft(root).unwrap().unwrap();
        assert_eq!(loaded_draft.step, 3);
        assert_eq!(loaded_draft.owner_id, "");

        let state_path = onboarding_completion_state_path(root);
        std::fs::write(&state_path, "{invalid state json").unwrap();
        assert_eq!(load_onboarding_completion_state(root).unwrap(), None);
        assert!(!state_path.exists());
        let corrupt_states: Vec<_> = std::fs::read_dir(state_path.parent().unwrap())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("onboarding_completion_state.json.corrupt-")
            })
            .collect();
        assert_eq!(corrupt_states.len(), 1);

        let completion = build_onboarding_completion_state(
            "fp-1",
            "999",
            "claude",
            OnboardingRerunPolicy::ReuseExisting,
            OnboardingCompletionStage::ChannelsResolved,
            true,
            true,
            None,
            &[],
        );
        save_onboarding_completion_state(root, &completion).unwrap();
        let loaded_state = load_onboarding_completion_state(root).unwrap().unwrap();
        assert_eq!(loaded_state.request_fingerprint, "fp-1");
        assert_eq!(
            loaded_state.stage,
            OnboardingCompletionStage::ChannelsResolved
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn discord_guild_channels_helpers_send_auth_and_format_errors() {
        let app = Router::new().route(
            "/guilds/42/channels",
            get(|req: Request| async move {
                let auth = req
                    .headers()
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                if auth == "Bot good-token" {
                    (StatusCode::OK, Json(json!([{"id": "101", "name": "ops"}]))).into_response()
                } else {
                    (StatusCode::FORBIDDEN, "denied").into_response()
                }
            })
            .post(|req: Request| async move {
                let auth = req
                    .headers()
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_string();
                if auth == "Bot good-token" {
                    (
                        StatusCode::CREATED,
                        Json(json!({"id": "202", "name": "ops"})),
                    )
                        .into_response()
                } else {
                    (StatusCode::BAD_REQUEST, "invalid").into_response()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let base = format!("http://{addr}/");
        let client = reqwest::Client::new();
        let listed = discord_list_guild_channels(&client, "good-token", &base, "42")
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["id"], "101");

        let list_err = discord_list_guild_channels(&client, "bad-token", &base, "42")
            .await
            .unwrap_err();
        assert_eq!(
            list_err,
            "Discord API 403 Forbidden while listing channels: denied"
        );

        let mapping: ChannelMapping = serde_json::from_value(json!({
            "channel_id": "",
            "channel_name": "ops",
            "role_id": "ops-agent"
        }))
        .unwrap();
        let created =
            discord_create_text_channel(&client, "good-token", &base, "42", "ops", &mapping)
                .await
                .unwrap();
        assert_eq!(created["id"], "202");

        let create_err =
            discord_create_text_channel(&client, "bad-token", &base, "42", "ops", &mapping)
                .await
                .unwrap_err();
        assert_eq!(
            create_err,
            "Discord API 400 Bad Request while creating channel 'ops': invalid"
        );

        server.abort();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn complete_stage_failpoint_persists_error_and_retry_flag() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let state = AppState::<()> {
            pg_pool: None,
            config: std::sync::Arc::new(crate::config::Config::default()),
            broadcast_tx: crate::eventbus::new_broadcast(),
            batch_buffer: Default::default(),
            health_registry: None,
            cluster_instance_id: None,
        };
        let body: CompleteBody = serde_json::from_value(json!({
            "token": "fixture-token",
            "guild_id": "73490000",
            "provider": "claude",
            "channels": [{
                "channel_id": "73490001",
                "channel_name": "ops",
                "role_id": "ops-agent"
            }]
        }))
        .unwrap();
        let options = CompleteExecutionOptions {
            fail_after_stage: Some(OnboardingCompletionStage::ChannelsResolved),
            ..CompleteExecutionOptions::default()
        };

        let (status, response) = complete_response_with_options(&state, &body, &options).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!response.ok);
        assert!(response.retry_recommended);
        assert_eq!(
            response.error.as_deref(),
            Some("test failpoint triggered after stage channels_resolved")
        );

        let persisted = load_onboarding_completion_state(root.path())
            .unwrap()
            .unwrap();
        assert_eq!(persisted.stage, OnboardingCompletionStage::ChannelsResolved);
        assert!(persisted.retry_recommended);
        assert_eq!(
            persisted.last_error.as_deref(),
            Some("test failpoint triggered after stage channels_resolved")
        );
    }
}
