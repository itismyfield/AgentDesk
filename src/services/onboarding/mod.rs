mod channel;
pub mod dependencies;
pub mod engine;
pub mod init;
pub mod memory;
mod provider;
pub mod secretary;
pub mod steps;

use init::{
    Artifact, InitChannel, OnboardingAgentKind, default_agent_prompt, default_shared_prompt,
    load_onboarding_config, merge_org_channels, onboarding_agent, onboarding_agent_index,
    onboarding_channel, onboarding_config_path, postgres_compose_yaml, write_with_backup,
};

pub use channel::{
    ChannelsBody, OnboardingChannelsResponse, OnboardingValidateTokenResponse, ValidateTokenBody,
    channels_post, validate_token,
};
pub use provider::{
    CheckProviderBody, GeneratePromptBody, OnboardingPromptResponse,
    OnboardingProviderCheckResponse, check_provider, generate_prompt, provider_login_status,
    require_provider,
};

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use adk_runtime::services::discord_http::{
    admitted, build_discord_reqwest_client, discord_api_base_url,
};
use axum::{Json, http::StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::config::session_hosts::configure_onboarding_core;
use crate::db::postgres::shared_config;
use crate::domain::bot_role::UtilityBotRole;
use crate::error::{AppError, AppResult};
use std::fs;

use crate::domain::provider::ProviderKind;
use crate::utils::discord::parse_owner_id;

const ONBOARDING_DRAFT_VERSION: u8 = 1;
const MAX_ONBOARDING_DRAFT_BYTES: usize = 128 * 1024;
const MAX_ONBOARDING_DRAFT_PROVIDER_BOTS: usize = 4;
const MAX_ONBOARDING_DRAFT_AGENTS: usize = 64;
const MAX_ONBOARDING_DRAFT_CHANNEL_ASSIGNMENTS: usize = 64;
const MAX_ONBOARDING_DRAFT_PROVIDER_STATUSES: usize = 8;
const MAX_ONBOARDING_DRAFT_FUTURE_SKEW_MS: i64 = 5 * 60 * 1000;
const ONBOARDING_NEW_AGENT_STATUS: &str = "idle";

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
struct OnboardingDraftBotInfo {
    valid: bool,
    bot_id: Option<String>,
    bot_name: Option<String>,
    error: Option<String>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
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

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
struct OnboardingDraftProviderStatus {
    installed: bool,
    logged_in: bool,
    version: Option<String>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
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
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<OnboardingAgentKind>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    secretary_answers: Option<Vec<Option<String>>>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
struct OnboardingDraftChannelAssignment {
    agent_id: String,
    agent_name: String,
    recommended_name: String,
    channel_id: String,
    channel_name: String,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct OnboardingDraft {
    version: u8,
    updated_at_ms: i64,
    step: u8,
    engine: Option<String>,
    #[serde(alias = "command_bots")]
    provider_bots: Vec<OnboardingDraftProviderBot>,
    #[serde(alias = "announce_token")]
    command_token: String,
    notify_token: String,
    #[serde(alias = "announce_bot_info")]
    command_bot_info: Option<OnboardingDraftBotInfo>,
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
        for (name, len, max) in [
            (
                "provider bot entries",
                self.provider_bots.len(),
                MAX_ONBOARDING_DRAFT_PROVIDER_BOTS,
            ),
            ("agents", self.agents.len(), MAX_ONBOARDING_DRAFT_AGENTS),
            (
                "channel assignments",
                self.channel_assignments.len(),
                MAX_ONBOARDING_DRAFT_CHANNEL_ASSIGNMENTS,
            ),
            (
                "provider statuses",
                self.provider_statuses.len(),
                MAX_ONBOARDING_DRAFT_PROVIDER_STATUSES,
            ),
        ] {
            if len > max {
                return Err(format!("onboarding draft exceeds max {name} ({max})"));
            }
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
            bot.bot_info = None;
        }
        self.command_token.clear();
        self.notify_token.clear();
        self.command_bot_info = None;
        self.notify_bot_info = None;
        self.confirm_rerun_overwrite = false;
        self.provider_statuses.clear();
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
    if completion_state.is_some_and(|state| state.partial_apply) {
        OnboardingResumeState::PartialApply
    } else if draft_available {
        OnboardingResumeState::DraftAvailable
    } else {
        OnboardingResumeState::None
    }
}

fn sanitize_owner_id(owner_id: Option<&str>) -> Option<String> {
    let trimmed = owner_id?.trim();
    parse_owner_id(Some(trimmed)).ok().flatten()?;
    Some(trimmed.to_string())
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
struct OnboardingDraftSecretPolicy {
    stores_raw_tokens: bool,
    returns_raw_tokens_in_draft: bool,
    masked_in_status_after_completion: bool,
    cleared_on_complete: bool,
    cleared_on_delete: bool,
}

const ONBOARDING_DRAFT_SECRET_POLICY: OnboardingDraftSecretPolicy = OnboardingDraftSecretPolicy {
    stores_raw_tokens: false,
    returns_raw_tokens_in_draft: false,
    masked_in_status_after_completion: true,
    cleared_on_complete: true,
    cleared_on_delete: true,
};

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct OnboardingDraftResponse {
    available: bool,
    completed: bool,
    draft: Option<OnboardingDraft>,
    setup_mode: OnboardingSetupMode,
    resume_state: OnboardingResumeState,
    completion_state: Option<OnboardingCompletionState>,
    secret_policy: OnboardingDraftSecretPolicy,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct OnboardingDraftSavedResponse {
    required: Vec<&'static str>,
    ok: bool,
    available: bool,
    draft: OnboardingDraft,
    secret_policy: OnboardingDraftSecretPolicy,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct OnboardingDraftDeletedResponse {
    ok: bool,
    available: bool,
    secret_policy: OnboardingDraftSecretPolicy,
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
    command: (),
    notify: (),
    provider2: (),
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct OnboardingConnectionStatus {
    completed: bool,
    bot_restart_required: bool,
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

fn bot_startup_settings(config: &crate::config::Config) -> impl PartialEq + '_ {
    let bots = config.discord.bots.iter().map(|(name, bot)| {
        let provider = bot.provider.as_deref();
        let provider = provider
            .and_then(ProviderKind::from_str_or_retired)
            .unwrap_or(ProviderKind::Claude);
        let channels = &bot.auth.allowed_channel_ids;
        (name, (&bot.token, provider, &bot.agent, channels))
    });
    bots.collect::<std::collections::HashMap<_, _>>()
}

pub async fn status(
    pool: Option<&sqlx::PgPool>,
    boot: &crate::config::Config,
) -> AppResult<(StatusCode, Json<OnboardingConnectionStatus>)> {
    let saved = saved_config();
    let changed = saved
        .as_ref()
        .is_ok_and(|saved| bot_startup_settings(saved) != bot_startup_settings(boot));
    let mut status = match pool {
        Some(pool) => status_pg(pool).await,
        None => saved.map(status_config),
    }
    .map_err(AppError::internal)?;
    status.bot_restart_required = changed;
    Ok((StatusCode::OK, Json(status)))
}

async fn onboarding_has_agents_pg(pool: &sqlx::PgPool) -> Result<bool, String> {
    sqlx::query_scalar::<_, bool>("SELECT COUNT(*) > 0 FROM agents")
        .fetch_one(pool)
        .await
        .map_err(|error| format!("check postgres onboarding agents: {error}"))
}

const GUILD_KEY: &str = "onboarding_guild_id";
const OWNER_KEY: &str = "onboarding_owner_id";
const PROVIDER_KEY: &str = "onboarding_provider";
const SECOND_PROVIDER_KEY: &str = "onboarding_provider_provider_2";

async fn status_pg(pool: &sqlx::PgPool) -> Result<OnboardingConnectionStatus, String> {
    use crate::db::agents::AgentChannelBindings;
    use sqlx::Row;

    let agents = sqlx::query(
        "SELECT id, name, provider, provider_channels, discord_channel_id,
                discord_channel_alt, discord_channel_cc, discord_channel_cdx
         FROM agents ORDER BY id",
    )
    .try_map(|row: sqlx::postgres::PgRow| {
        Ok(OnboardingAgent {
            agent_id: row.try_get("id")?,
            name: row.try_get("name")?,
            channel_id: AgentChannelBindings::from_row(&row)?.primary_channel(),
        })
    })
    .fetch_all(pool)
    .await
    .map_err(|error| format!("load postgres onboarding agents: {error}"))?;
    let keys = [GUILD_KEY, OWNER_KEY, PROVIDER_KEY, SECOND_PROVIDER_KEY];
    let rows = shared_config::values::<String>(pool, &keys)
        .await
        .map_err(|error| format!("load postgres onboarding kv_meta: {error}"))?;
    let mut saved: std::collections::HashMap<_, _> = rows.into_iter().collect();
    Ok(connection_status(
        !agents.is_empty(),
        agents,
        saved.remove(GUILD_KEY),
        sanitize_owner_id(saved.remove(OWNER_KEY).as_deref()),
        BotProviders {
            provider: saved.remove(PROVIDER_KEY),
            provider2: saved.remove(SECOND_PROVIDER_KEY),
        },
    ))
}

fn connection_status(
    completed: bool,
    agents: Vec<OnboardingAgent>,
    guild_id: Option<String>,
    owner_id: Option<String>,
    bot_providers: BotProviders,
) -> OnboardingConnectionStatus {
    let root = crate::config::runtime_root();
    let completion_state = root
        .as_deref()
        .and_then(|root| load_onboarding_completion_state(root).ok().flatten());
    let draft_available = root.is_some_and(|root| onboarding_draft_path(&root).is_file());
    OnboardingConnectionStatus {
        completed,
        bot_restart_required: false,
        agent_count: agents.len() as i64,
        agents,
        guild_id,
        owner_id,
        bot_providers,
        bot_tokens: RedactedBotTokens::default(),
        draft_available,
        setup_mode: onboarding_setup_mode(completed),
        resume_state: onboarding_resume_state(draft_available, completion_state.as_ref()),
        completion_state: serde_json::to_value(&completion_state).unwrap_or_default(),
        partial_apply: completion_state
            .as_ref()
            .is_some_and(|state| state.partial_apply),
        retry_recommended: completion_state
            .as_ref()
            .is_some_and(|state| state.retry_recommended),
        rerun_policy: json!(DEFAULT_RERUN_POLICY),
    }
}

fn saved_config() -> Result<crate::config::Config, String> {
    match crate::config::runtime_root() {
        Some(root) => load_onboarding_config(&onboarding_config_path(&root)),
        None => Ok(crate::config::Config::default()),
    }
}

pub fn engine_status() -> engine::OnboardingEnginesResponse {
    engine::status(&saved_config().unwrap_or_default())
}

fn status_config(config: crate::config::Config) -> OnboardingConnectionStatus {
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
    let bots = &config.discord.bots;
    let provider = |key: &str| bots.get(key).and_then(|bot| bot.provider.clone());
    connection_status(
        config.discord.guild_id.is_some() && !config.agents.is_empty(),
        agents,
        config.discord.guild_id,
        config.discord.owner_id.map(|id| id.to_string()),
        BotProviders {
            provider: provider("provider"),
            provider2: provider("provider_2"),
        },
    )
}

pub async fn draft_get(
    pool: Option<&sqlx::PgPool>,
) -> AppResult<(StatusCode, Json<OnboardingDraftResponse>)> {
    let completed = if let Some(pool) = pool {
        onboarding_has_agents_pg(pool)
            .await
            .map_err(AppError::internal)?
    } else {
        crate::config::runtime_root()
            .as_ref()
            .and_then(|root| load_onboarding_config(&onboarding_config_path(root)).ok())
            .is_some_and(|config| config.discord.guild_id.is_some() && !config.agents.is_empty())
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
        Json(OnboardingDraftResponse {
            available,
            completed,
            draft,
            setup_mode: onboarding_setup_mode(completed),
            resume_state: onboarding_resume_state(available, completion_state.as_ref()),
            completion_state,
            secret_policy: ONBOARDING_DRAFT_SECRET_POLICY,
        }),
    ))
}

pub async fn draft_put(
    body: OnboardingDraft,
) -> AppResult<(StatusCode, Json<OnboardingDraftSavedResponse>)> {
    let root = crate::config::runtime_root()
        .ok_or_else(|| AppError::internal("cannot determine runtime root"))?;

    crate::runtime_layout::ensure_runtime_layout(&root).map_err(|error| {
        AppError::internal(format!("failed to prepare runtime layout: {error}"))
    })?;

    let draft = body.normalize().map_err(AppError::bad_request)?;
    let required = draft.required();
    let draft = draft.redact_secrets();

    save_onboarding_draft(&root, &draft).map_err(AppError::internal)?;

    Ok((
        StatusCode::OK,
        Json(OnboardingDraftSavedResponse {
            required,
            ok: true,
            available: true,
            draft,
            secret_policy: ONBOARDING_DRAFT_SECRET_POLICY,
        }),
    ))
}

pub async fn draft_delete() -> AppResult<(StatusCode, Json<OnboardingDraftDeletedResponse>)> {
    let root = crate::config::runtime_root()
        .ok_or_else(|| AppError::internal("cannot determine runtime root"))?;

    clear_onboarding_draft(&root).map_err(AppError::internal)?;

    Ok((
        StatusCode::OK,
        Json(OnboardingDraftDeletedResponse {
            ok: true,
            available: false,
            secret_policy: ONBOARDING_DRAFT_SECRET_POLICY,
        }),
    ))
}

#[derive(Debug, Deserialize, Clone)]
pub struct CompleteBody {
    #[serde(skip)]
    database: Option<crate::config::DatabaseConfig>,
    pub token: String,
    #[serde(alias = "announce_token")]
    pub command_token: Option<String>,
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
    pub engine: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct ChannelMapping {
    pub channel_id: String,
    pub channel_name: String,
    pub role_id: String,
    pub kind: Option<OnboardingAgentKind>,
    pub description: Option<String>,
    pub system_prompt: Option<String>,
    pub secretary_answers: Option<Vec<Option<String>>>,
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
    kind: Option<OnboardingAgentKind>,
    description: Option<String>,
    system_prompt: Option<String>,
    secretary_answers: Option<Vec<Option<String>>>,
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

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum OnboardingCompletionStage {
    ChannelsResolved,
    ArtifactsPersisted,
    Completed,
}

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
    adk_runtime::services::disk_monitor::atomic_write(path, &content)
        .map_err(|e| format!("failed to write {label} {}: {e}", path.display()))
}

fn load_onboarding_draft(runtime_root: &Path) -> Result<Option<OnboardingDraft>, String> {
    let path = onboarding_draft_path(runtime_root);
    let Some(mut draft) =
        load_json_with_quarantine::<OnboardingDraft>(&path, "onboarding draft", "draft")?
    else {
        return Ok(None);
    };
    draft.owner_id = sanitize_owner_id(Some(&draft.owner_id)).unwrap_or_default();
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

fn build_onboarding_completion_state(
    request_fingerprint: &str,
    guild_id: &str,
    provider: &str,
    rerun_policy: OnboardingRerunPolicy,
    stage: OnboardingCompletionStage,
    partial_apply: bool,
    resolved_channels: &[ResolvedChannelMapping],
) -> OnboardingCompletionState {
    OnboardingCompletionState {
        request_fingerprint: request_fingerprint.to_string(),
        guild_id: guild_id.trim().to_string(),
        provider: provider.trim().to_string(),
        rerun_policy: rerun_policy.as_str().to_string(),
        stage,
        partial_apply,
        retry_recommended: partial_apply,
        updated_at_ms: now_unix_ms(),
        last_error: None,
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
#[derive(Clone, Copy, Serialize)]
struct OnboardingCompletionPolicy {
    applied: OnboardingRerunPolicy,
    explicit: bool,
    supported: [OnboardingRerunPolicy; 2],
}

const DEFAULT_RERUN_POLICY: OnboardingCompletionPolicy = OnboardingCompletionPolicy {
    applied: OnboardingRerunPolicy::ReuseExisting,
    explicit: false,
    supported: [
        OnboardingRerunPolicy::ReuseExisting,
        OnboardingRerunPolicy::ReplaceExisting,
    ],
};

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

type CompleteReply = (StatusCode, Box<OnboardingCompleteResponse>);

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
                "category": mapping.category,
            }))
        })
        .collect::<Result<Vec<_>, String>>()?;

    channels.sort_by_key(|a| a.to_string());
    let payload = json!({
        "guild_id": body.guild_id.trim(),
        "provider": provider.trim(),
        "channels": channels,
    });

    let mut hasher = Sha256::new();
    hasher.update(payload.to_string().as_bytes());
    Ok(hex::encode(hasher.finalize()))
}

pub async fn discord_get(
    client: &reqwest::Client,
    token: &str,
    path: &str,
) -> reqwest::Result<reqwest::Response> {
    let request = client
        .get(format!("{}{path}", discord_api_base_url()))
        .header("Authorization", format!("Bot {token}"));
    admitted(request.send()).await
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
    let request = request.header("Authorization", format!("Bot {}", token));
    let resp = admitted(request.send())
        .await
        .map_err(|e| format!("failed to {send_op}: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        return Err(format!("Discord API {status} while {status_op}"));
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

impl ChannelMapping {
    fn resolved(
        &self,
        id: &str,
        name: &str,
        resolution: ChannelResolutionKind,
    ) -> Result<ResolvedChannelMapping, String> {
        Ok(ResolvedChannelMapping {
            channel_id: id.into(),
            channel_name: name.into(),
            requested_channel_name: desired_channel_name(self)?,
            role_id: self.role_id.clone(),
            kind: self.kind,
            description: self.description.clone(),
            system_prompt: self.system_prompt.clone(),
            secretary_answers: self.secretary_answers.clone(),
            created: false,
            resolution,
        })
    }
}

fn write_credential_token(
    runtime_root: &Path,
    bot_name: &str,
    token: Option<&str>,
) -> Result<(), String> {
    crate::runtime_layout::ensure_credential_layout(runtime_root)?;
    let path = crate::runtime_layout::credential_token_path(runtime_root, bot_name);
    match token.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value)
            if crate::utils::secret_file::audit_or_harden_secret_file(&path, "onboarding")
                && std::fs::read_to_string(&path).is_ok_and(|s| s.trim() == value) =>
        {
            Ok(())
        }
        Some(value) => crate::utils::secret_file::write_secret_file(&path, format!("{value}\n")),
        None => crate::runtime_layout::remove_file_if_present(&path).map(|_| ()),
    }
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod credential_token_permission_tests {
    use super::*;

    #[test]
    fn write_credential_token_creates_owner_only_secret_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(crate::runtime_layout::config_dir(root)).unwrap();

        crate::runtime_layout::ensure_credential_layout(root).unwrap();
        let untouched = crate::runtime_layout::credential_token_path(root, "announce");
        std::fs::write(&untouched, "untouched").unwrap();
        write_credential_token(root, "command", Some("command-token")).unwrap();

        let token_path = crate::runtime_layout::credential_token_path(root, "command");
        assert_eq!(
            std::fs::read_to_string(&token_path).unwrap(),
            "command-token\n"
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
        write_credential_token(root, "command", None).unwrap();
        assert!(!token_path.exists());
        assert_eq!(std::fs::read_to_string(untouched).unwrap(), "untouched");
    }
}

fn secondary_provider(body: &CompleteBody, provider: &str) -> String {
    normalized_optional_text(body.provider_provider_2.as_deref()).unwrap_or_else(
        || match provider {
            "codex" => "claude".into(),
            _ => "codex".into(),
        },
    )
}

fn representatives(
    channels: &[ResolvedChannelMapping],
) -> impl Iterator<Item = &ResolvedChannelMapping> {
    let mut seen = std::collections::BTreeSet::new();
    channels.iter().filter(move |c| seen.insert(&c.role_id))
}

fn validate_unique_roles<'a>(roles: impl Iterator<Item = &'a str>) -> Result<(), String> {
    let mut seen = std::collections::BTreeSet::new();
    for role in roles {
        if !seen.insert(role) {
            return Err(format!(
                "duplicate onboarding agent id '{role}' in completion payload"
            ));
        }
    }
    Ok(())
}

fn validate_unique_resolved_channels(
    resolved_channels: &[ResolvedChannelMapping],
) -> Result<(), String> {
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

async fn collect_onboarding_conflicts_pg(
    db: impl sqlx::PgExecutor<'_>,
    runtime_root: &Path,
    provider: &str,
    resolved_channels: &[ResolvedChannelMapping],
    rerun_policy: OnboardingRerunPolicy,
) -> Result<Vec<String>, String> {
    validate_unique_resolved_channels(resolved_channels)?;

    let config = load_onboarding_config(&onboarding_config_path(runtime_root))?;
    use crate::db::agents::AgentChannelBindings;
    use sqlx::Row;
    let roles: Vec<_> = representatives(resolved_channels)
        .map(|c| c.role_id.as_str())
        .collect();
    let db_agents = sqlx::query(
        "SELECT id, provider, provider_channels, discord_channel_id, discord_channel_alt,
                discord_channel_cc, discord_channel_cdx,
                CASE WHEN id = ANY($1) THEN description END AS description,
                CASE WHEN id = ANY($1) THEN system_prompt END AS system_prompt
         FROM agents ORDER BY id",
    )
    .bind(roles)
    .try_map(|row: sqlx::postgres::PgRow| {
        let bindings = AgentChannelBindings::from_row(&row)?;
        Ok((
            row.try_get::<String, _>("id")?,
            bindings.provider.clone(),
            bindings.primary_channel(),
            row.try_get::<Option<String>, _>("description")?,
            row.try_get::<Option<String>, _>("system_prompt")?,
            bindings,
        ))
    })
    .fetch_all(db)
    .await
    .map_err(|e| format!("failed to query postgres agents for onboarding: {e}"))?;

    let mut conflicts = Vec::new();
    let reuse = rerun_policy == OnboardingRerunPolicy::ReuseExisting;

    let selected = |id: &str, role: &str| {
        resolved_channels
            .iter()
            .any(|c| c.role_id == role && c.channel_id == id)
    };
    for mapping in resolved_channels {
        if reuse
            && let Some((
                _,
                existing_provider,
                existing_channel_id,
                existing_description,
                existing_prompt,
                _,
            )) = db_agents.iter().find(|agent| agent.0 == mapping.role_id)
        {
            if let Some(existing) = normalized_optional_text(existing_channel_id.as_deref())
                && !selected(&existing, &mapping.role_id)
            {
                conflicts.push(format!(
                    "agent '{}' already uses Discord channel '{}' in DB; rerun_policy=reuse_existing refuses to replace it with '{}'",
                    mapping.role_id, existing, mapping.channel_id
                ));
            }
            if let Some(existing) = normalized_optional_text(existing_provider.as_deref())
                && existing != provider
            {
                conflicts.push(format!(
                    "agent '{}' already uses provider '{}' in config DB state; rerun_policy=reuse_existing refuses to replace it with '{}'",
                    mapping.role_id, existing, provider
                ));
            }
            for (field, existing, requested) in [
                ("description", existing_description, &mapping.description),
                ("system prompt", existing_prompt, &mapping.system_prompt),
            ] {
                if let (Some(existing), Some(requested)) = (
                    normalized_optional_text(existing.as_deref()),
                    normalized_optional_text(requested.as_deref()),
                ) && existing != requested
                {
                    conflicts.push(format!(
                        "agent '{}' already has a different {field} in DB; rerun_policy=reuse_existing refuses to overwrite it",
                        mapping.role_id
                    ));
                }
            }
        }

        if let Some((other_agent_id, ..)) = db_agents
            .iter()
            .find(|agent| agent.5.binds_channel(&mapping.channel_id) && agent.0 != mapping.role_id)
        {
            conflicts.push(format!(
                "Discord channel '{}' is already assigned to agent '{}' in DB",
                mapping.channel_id, other_agent_id
            ));
        }

        let matches_name = |name: &String| {
            name == &mapping.channel_name || name == &mapping.requested_channel_name
        };
        let existing = match onboarding_agent_index(&config, &mapping.role_id, mapping.kind) {
            Ok(index) => index.map(|index| &config.agents[index]),
            Err(error) => {
                conflicts.push(error);
                continue;
            }
        };
        let stored = db_agents.iter().find(|agent| agent.0 == mapping.role_id);
        let configured_id = existing
            .and_then(|agent| agent.channels.get(provider))
            .and_then(|c| c.channel_id());
        if mapping.resolution == ChannelResolutionKind::ExistingChannel {
            let db_id = stored.and_then(|a| a.5.selected_channel(Some(provider)));
            let mut ids = [db_id.as_ref(), configured_id.as_ref()]
                .into_iter()
                .flatten()
                .peekable();
            if ids.peek().is_none() || ids.any(|id| id != &mapping.channel_id) {
                conflicts.push(format!(
                    "Select #{} by ID to confirm ownership for '{}'",
                    mapping.channel_name, mapping.role_id
                ));
            }
        }
        if mapping.channel_id.is_empty()
            && (configured_id.is_some() || stored.is_some_and(|a| a.2.is_some()))
            && !resolved_channels
                .iter()
                .any(|c| c.role_id == mapping.role_id && !c.channel_id.is_empty())
        {
            conflicts.push(format!(
                "Recheck the existing channel for '{}' before creating another",
                mapping.role_id
            ));
        }
        if reuse && let Some(agent) = existing {
            if mapping
                .kind
                .is_some_and(|kind| kind.configured() != agent.kind)
            {
                conflicts.push(format!(
                    "agent '{}' already has a different kind; rerun_policy=reuse_existing refuses to overwrite it",
                    mapping.role_id
                ));
            }
            if agent.provider != provider {
                conflicts.push(format!(
                    "agent '{}' already uses provider '{}' in agentdesk.yaml; rerun_policy=reuse_existing refuses to replace it with '{}'",
                    mapping.role_id, agent.provider, provider
                ));
            }
            if let Some(existing) = agent.channels.get(provider) {
                let conflicts_with_existing = if let Some(id) = existing.channel_id() {
                    !selected(&id, &mapping.role_id)
                } else {
                    let names = existing.all_names();
                    !names.is_empty() && !names.iter().any(matches_name)
                };
                if conflicts_with_existing {
                    conflicts.push(format!(
                        "agent '{}' already maps to a different channel in agentdesk.yaml; rerun_policy=reuse_existing refuses to replace it",
                        mapping.role_id
                    ));
                }
            }
        }

        for agent in config
            .agents
            .iter()
            .filter(|agent| agent.id != mapping.role_id)
        {
            let Some(existing) = agent.channels.get(provider) else {
                continue;
            };
            if existing.channel_id().as_deref() == Some(mapping.channel_id.as_str())
                || existing.all_names().iter().any(matches_name)
            {
                conflicts.push(format!(
                    "agent '{}' already owns channel '{}' in agentdesk.yaml",
                    agent.id, mapping.channel_id
                ));
            }
        }
    }

    Ok(conflicts)
}

const ONBOARDING_PLAINTEXT_TOKEN_KEYS: [&str; 6] = [
    "onboarding_bot_token",
    "onboarding_command_token",
    "onboarding_announce_token",
    "onboarding_notify_token",
    "onboarding_provider_token_2",
    "onboarding_command_token_2",
];

async fn persist_onboarding_pg(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    body: &CompleteBody,
    provider: &str,
    resolved_channels: &[ResolvedChannelMapping],
) -> Result<(), String> {
    shared_config::delete_kv_meta(&mut *tx, &ONBOARDING_PLAINTEXT_TOKEN_KEYS)
        .await
        .map_err(|error| format!("failed to clear postgres onboarding token keys: {error}"))?;

    let owner = normalized_optional_text(body.owner_id.as_deref());
    let second = normalized_optional_text(body.provider_provider_2.as_deref());
    let settings = [
        ("onboarding_command_provider_2", None),
        (GUILD_KEY, Some(body.guild_id.trim().to_string())),
        (PROVIDER_KEY, Some(provider.to_string())),
        (OWNER_KEY, owner),
        (SECOND_PROVIDER_KEY, second),
        ("onboarding_complete", Some("true".to_string())),
    ];
    let (keys, values): (Vec<_>, Vec<_>) = settings.into_iter().unzip();
    shared_config::replace_kv_meta(&mut *tx, keys, values)
        .await
        .map_err(|error| format!("failed to persist postgres onboarding kv_meta: {error}"))?;

    let config = saved_config()?;
    for mapping in representatives(resolved_channels) {
        let index = onboarding_agent_index(&config, &mapping.role_id, mapping.kind)?
            .ok_or_else(|| format!("agent '{}' is missing from agentdesk.yaml", mapping.role_id))?;
        crate::db::agents::store_onboarded_agent_pg(
            &mut tx,
            &crate::db::agents::OnboardedAgent {
                id: &mapping.role_id,
                description: mapping.description.as_deref(),
                system_prompt: mapping.system_prompt.as_deref(),
                new_status: ONBOARDING_NEW_AGENT_STATUS,
            },
        )
        .await
        .map_err(|error| {
            format!(
                "failed to upsert postgres agent {}: {error}",
                mapping.role_id
            )
        })?;
        crate::services::settings::startup::upsert_agent_from_config_pg(
            &mut tx,
            &config.agents[index],
        )
        .await?;
    }

    tx.commit()
        .await
        .map_err(|error| format!("failed to commit postgres onboarding transaction: {error}"))
}

pub async fn complete(
    pool: Option<&sqlx::PgPool>,
    config: &crate::config::Config,
    body: CompleteBody,
) -> (StatusCode, Json<Box<OnboardingCompleteResponse>>) {
    let (status, response) = async {
        let live = crate::config_live_reload::current();
        let mut plan = plan_completion(live.as_deref().unwrap_or(config), &body)?;
        let (_lease, channels) =
            steps::check(&mut plan, pool, true)
                .await
                .map_err(|(_, reply)| {
                    plan.ctx
                        .bad_request(reply["action"].as_str().unwrap_or_default().into())
                })?;
        save_completion(pool.unwrap(), plan, channels).await
    }
    .await
    .unwrap_or_else(std::convert::identity);
    (status, Json(response))
}

struct CompleteErrorContext {
    provider: String,
    policy: OnboardingCompletionPolicy,
}

impl CompleteErrorContext {
    fn bad_request(&self, error: String) -> CompleteReply {
        self.reply(StatusCode::BAD_REQUEST, None, Some(error), Vec::new())
    }

    fn internal(&self, error: String) -> CompleteReply {
        self.reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
            Some(error),
            Vec::new(),
        )
    }

    fn reply(
        &self,
        status: StatusCode,
        completion_state: Option<&OnboardingCompletionState>,
        error: Option<String>,
        conflicts: Vec<String>,
    ) -> CompleteReply {
        let response = OnboardingCompleteResponse {
            ok: status.is_success(),
            provider: self.provider.clone(),
            partial_apply: completion_state.is_some_and(|state| state.partial_apply),
            retry_recommended: completion_state.is_some_and(|state| state.retry_recommended),
            completion_state: completion_state.cloned(),
            rerun_policy: self.policy,
            error,
            conflicts: (!conflicts.is_empty()).then_some(conflicts),
            agents_created: None,
            channels_created: None,
            checklist: None,
            artifacts: None,
        };
        (status, Box::new(response))
    }
}

fn fail_and_persist_completion_state(
    ctx: &CompleteErrorContext,
    root: &Path,
    completion_state: &mut OnboardingCompletionState,
    error: String,
) -> CompleteReply {
    completion_state.last_error = Some(error);
    let _ = save_onboarding_completion_state(root, completion_state);
    ctx.reply(
        StatusCode::INTERNAL_SERVER_ERROR,
        Some(completion_state),
        completion_state.last_error.clone(),
        Vec::new(),
    )
}

fn validate_complete_request(
    body: &CompleteBody,
    provider: &str,
) -> Result<(CompleteErrorContext, String), CompleteReply> {
    let mut ctx = CompleteErrorContext {
        provider: provider.into(),
        policy: DEFAULT_RERUN_POLICY,
    };
    if body.guild_id.trim().is_empty() {
        return Err(ctx.bad_request("guild_id is required for onboarding completion".into()));
    }
    parse_owner_id(body.owner_id.as_deref()).map_err(|error| ctx.bad_request(error))?;
    ctx.policy.explicit = body
        .rerun_policy
        .as_ref()
        .is_some_and(|p| !p.trim().is_empty());
    ctx.policy.applied = OnboardingRerunPolicy::parse(body.rerun_policy.as_deref())
        .map_err(|error| ctx.bad_request(error))?;
    if crate::domain::provider::retired_provider_id(provider).is_some() {
        return Err(ctx.bad_request(format!(
            "provider {provider:?} is retired; select a supported provider"
        )));
    }
    if body.template.as_deref() == Some("solo")
        && let Some(first) = body.channels.first()
    {
        if body.channels.iter().any(|m| {
            m.role_id != first.role_id
                || m.kind != first.kind
                || m.description != first.description
                || m.system_prompt != first.system_prompt
                || m.secretary_answers != first.secretary_answers
        }) {
            return Err(ctx.bad_request("solo requires a single agent definition".into()));
        }
    } else {
        validate_unique_roles(body.channels.iter().map(|mapping| mapping.role_id.as_str()))
            .map_err(|error| ctx.bad_request(error))?;
    }
    let mut targets = std::collections::BTreeSet::new();
    for mapping in &body.channels {
        let id = mapping.channel_id.trim();
        if !id.is_empty()
            && (!is_discord_channel_id(id) || id.parse::<std::num::NonZeroU64>().is_err())
        {
            return Err(ctx.bad_request(
                "Select a valid Discord channel ID or leave it empty for creation".into(),
            ));
        }
        let key = if is_discord_channel_id(&mapping.channel_id) {
            (true, mapping.channel_id.trim().to_owned())
        } else {
            (
                false,
                desired_channel_name(mapping).map_err(|e| ctx.bad_request(e))?,
            )
        };
        if !targets.insert(key) {
            return Err(ctx.bad_request("duplicate channel".into()));
        }
        crate::utils::input_validation::validate_agent_id(&mapping.role_id)
            .map_err(|error| ctx.bad_request(error.to_string()))?;
    }
    let fingerprint =
        requested_channel_fingerprint(body, provider).map_err(|error| ctx.bad_request(error))?;
    Ok((ctx, fingerprint))
}

fn load_existing_completion_for_request(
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
            if let Some(prior) = state.channels.iter().find(|c| {
                c.role_id == target.role_id
                    && c.requested_channel_name
                        == target.channel_name.trim().trim_start_matches('#')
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
            return Err(ctx.reply(
                StatusCode::CONFLICT, Some(state),
                Some("Restore the interrupted plan. For an unconfirmed creation, explicitly select the matching Discord channel and recheck permissions.".into()),
                Vec::new(),
            ));
        }
    }

    Ok(existing_completion_state)
}

fn bindings_intact(root: &Path, channels: &[ResolvedChannelMapping]) -> bool {
    let org = crate::runtime_layout::org_schema_path(root);
    let Ok(saved) = fs::read_to_string(org) else {
        return false;
    };
    let bindings: Vec<_> = channels.iter().map(InitChannel::from).collect();
    merge_org_channels(&saved, &bindings, "").is_ok_and(|result| result == saved)
        && crate::runtime_layout::shared_prompt_path(root).is_file()
}

impl From<&ResolvedChannelMapping> for InitChannel {
    fn from(c: &ResolvedChannelMapping) -> Self {
        Self {
            id: c.channel_id.clone(),
            name: c.channel_name.clone(),
            role: c.role_id.clone(),
        }
    }
}

fn write_agentdesk_config(
    root: &Path,
    body: &CompleteBody,
    provider: &str,
    channels: &[ResolvedChannelMapping],
) -> Result<(), String> {
    use crate::services::channel_roles::config_projection::{
        find_channel_binding, role_projection_from_channel,
    };
    use std::num::NonZeroU64;
    let path = onboarding_config_path(root);
    let mut config = load_onboarding_config(&path)?;
    configure_onboarding_core(
        &mut config,
        body.engine.as_deref(),
        crate::services::session_host::registry::onboarding_core,
    )?;
    if let Some(database) = &body.database {
        config.database = database.clone();
    }
    let bindings: Vec<_> = channels.iter().map(InitChannel::from).collect();
    let mut requested = Vec::new();
    for c in channels {
        let id: NonZeroU64 = c.channel_id.parse().map_err(|_| "invalid channel id")?;
        if let Some((agent, _, _)) = find_channel_binding(&config, id.into(), Some(&c.channel_name))
            && agent.id != c.role_id
        {
            return Err(format!("channel {id} belongs to {}", agent.id));
        }
        requested.push(id.get());
    }
    let org = crate::runtime_layout::org_schema_path(root);
    let existing = if org.exists() {
        fs::read_to_string(&org).map_err(|e| e.to_string())?
    } else {
        let name = if body.template.as_deref() == Some("solo") {
            "My Agent Org"
        } else {
            "Small Team Org"
        };
        format!(
            "version: 1\nname: {name}\nprompts_root: config\nskills_root: skills\nagents: {{}}\nchannels: {{by_id: {{}}}}\n"
        )
    };
    let yaml = merge_org_channels(&existing, &bindings, provider)?;
    config.discord.guild_id = Some(channel::runtime_guild_id(body).trim().to_string());
    config.discord.owner_id = parse_owner_id(body.owner_id.as_deref())?;
    let mut prompts = Vec::new();
    for c in representatives(channels) {
        if ProviderKind::from_str(provider) == Some(ProviderKind::Antigravity) {
            config.agy_acp.enabled = true;
        }
        let agent = onboarding_agent(&mut config, &c.role_id, provider, c.kind)?;
        let channel = onboarding_channel(root, agent, provider, &c.channel_id, &c.channel_name)?;
        let prompt = if channel.prompt_file().is_some()
            || crate::config::runtime_root().as_deref() == Some(root)
        {
            PathBuf::from(role_projection_from_channel(agent, provider, &channel).prompt_file)
        } else {
            crate::runtime_layout::managed_agents_root(root)
                .join(&agent.id)
                .join("IDENTITY.md")
        };
        prompts.push((prompt, c));
        agent.channels.insert(provider, channel);
    }
    let mut upsert = |secondary, token: &str, provider: &str| {
        let discord = &mut config.discord;
        let bot = discord.upsert_provider_bot(secondary, token, provider);
        if let Some(ids) = &mut bot.auth.allowed_channel_ids
            && !ids.is_empty()
        {
            ids.extend_from_slice(&requested);
            ids.sort_unstable();
            ids.dedup();
        }
    };
    upsert(false, &body.token, provider);
    if let Some(token) = normalized_optional_text(body.provider_token_2.as_deref()) {
        upsert(true, &token, &secondary_provider(body, provider));
    } else {
        config.discord.bots.remove("provider_2");
    }
    let rendered =
        crate::config::render_config_for_path(&path, &config).map_err(|e| e.to_string())?;
    secretary::save(
        &crate::runtime_layout::shared_prompt_path(root),
        default_shared_prompt(),
        &[],
    )?;
    for (path, c) in prompts {
        let base = c
            .system_prompt
            .clone()
            .unwrap_or_else(|| default_agent_prompt(&c.role_id));
        let answers = c
            .secretary_answers
            .as_deref()
            .filter(|_| c.kind == Some(OnboardingAgentKind::Secretary));
        secretary::save(&path, &base, answers.unwrap_or_default())?;
    }
    let db = &config.database;
    if db.enabled {
        Artifact::Compose
            .write(
                &root.join("docker-compose.postgres.yml"),
                &postgres_compose_yaml(db),
            )
            .map_err(|e| e.to_string())?;
    }
    write_with_backup(&org, &yaml).map_err(|e| e.to_string())?;
    Artifact::Secret
        .write(&path, &rendered)
        .map_err(|e| e.to_string())
}

fn persist_complete_filesystem_artifacts(
    root: &Path,
    body: &CompleteBody,
    provider: &str,
    resolved_channels: &[ResolvedChannelMapping],
) -> Result<serde_json::Value, String> {
    let config_dir = crate::runtime_layout::config_dir(root);
    std::fs::create_dir_all(&config_dir).map_err(|error| {
        format!(
            "failed to create config dir {}: {error}",
            config_dir.display()
        )
    })?;
    let workspaces_dir = root.join("workspaces");
    write_agentdesk_config(root, body, provider, resolved_channels)
        .map_err(|error| format!("failed to write agentdesk.yaml: {error}"))?;
    for (name, token) in [
        (
            UtilityBotRole::Command.alias(),
            body.command_token.as_deref(),
        ),
        ("notify", body.notify_token.as_deref()),
    ] {
        write_credential_token(root, name, token)
            .map_err(|error| format!("failed to write {name} credential: {error}"))?;
    }
    let credential_path = |name| {
        crate::runtime_layout::credential_token_path(root, name)
            .display()
            .to_string()
    };
    Ok(json!({
        "config_path": onboarding_config_path(root).display().to_string(),
        "workspace_root": workspaces_dir.display().to_string(),
        "workspace_count": representatives(resolved_channels).count(),
        "command_credential_path": credential_path(UtilityBotRole::Command.alias()),
        "notify_credential_path": credential_path("notify"),
    }))
}

pub struct CompletionPlan {
    body: CompleteBody,
    ctx: CompleteErrorContext,
    request_fingerprint: String,
}

pub fn plan_completion(
    config: &crate::config::Config,
    body: &CompleteBody,
) -> Result<CompletionPlan, CompleteReply> {
    let mut body = channel::apply_config_defaults(config, body);
    if let Some(provider) = body.provider.as_deref().and_then(ProviderKind::from_str) {
        body.provider = Some(provider.as_str().into());
    }
    if body.provider_token_2.is_some() {
        let second = secondary_provider(&body, body.provider.as_deref().unwrap_or("claude"));
        body.provider_provider_2 = Some(
            ProviderKind::from_str(&second)
                .map(|p| p.as_str().to_owned())
                .unwrap_or(second),
        );
    }
    for mapping in &mut body.channels {
        mapping.role_id = mapping.role_id.trim().to_string();
    }
    let provider = body.provider.as_deref().unwrap_or("claude");
    let (ctx, request_fingerprint) = validate_complete_request(&body, provider)?;
    Ok(CompletionPlan {
        body,
        ctx,
        request_fingerprint,
    })
}

async fn save_completion(
    pool: &sqlx::PgPool,
    plan: CompletionPlan,
    mut resolved_channels: Vec<ResolvedChannelMapping>,
) -> Result<CompleteReply, CompleteReply> {
    let body = &plan.body;
    let ctx = plan.ctx;
    let provider = ctx.provider.as_str();
    let request_fingerprint = plan.request_fingerprint;
    let err = |error| ctx.internal(error);
    let root = crate::config::runtime_root().ok_or_else(|| err("missing runtime root".into()))?;
    crate::runtime_layout::ensure_runtime_layout(&root).map_err(|e| err(e.to_string()))?;
    let mut tx = crate::db::agents::begin_definition_edit_pg(pool)
        .await
        .map_err(|e| err(e.to_string()))?;
    let conflicts = collect_onboarding_conflicts_pg(
        &mut *tx,
        &root,
        provider,
        &resolved_channels,
        ctx.policy.applied,
    )
    .await
    .map_err(err)?;
    if !conflicts.is_empty() {
        return Err(ctx.reply(
            StatusCode::CONFLICT,
            None,
            Some("Check existing bindings. Select an existing channel by ID when ownership is unclear.".into()),
            conflicts,
        ));
    }
    let current = load_existing_completion_for_request(&ctx, &root, &request_fingerprint, body)?;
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
    let checkpoint = |stage, partial, channels: &[ResolvedChannelMapping]| {
        let state = build_onboarding_completion_state(
            &request_fingerprint,
            &body.guild_id,
            provider,
            ctx.policy.applied,
            stage,
            partial,
            channels,
        );
        save_onboarding_completion_state(&root, &state).map_err(err)?;
        Ok::<_, CompleteReply>(state)
    };
    let roles: Vec<_> = representatives(&resolved_channels)
        .map(|c| c.role_id.as_str())
        .collect();
    let existing = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM agents WHERE id = ANY($1)")
        .bind(&roles)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| err("Recheck existing agents before saving".into()))?;
    let count = roles.len().saturating_sub(existing as usize);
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
            checkpoint(OnboardingCompletionStage::ChannelsResolved, true, &progress)
        };
        let mut intent = record(&resolved_channels)?;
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
            return Err(fail_and_persist_completion_state(&ctx, &root, &mut intent,
                "Discord creation unconfirmed. Refresh the list and select the matching channel before retrying.".into()));
        };
        target.channel_id = id.into();
        target.created = true;
        record(&resolved_channels)?;
    }
    validate_unique_resolved_channels(&resolved_channels).map_err(|e| ctx.bad_request(e))?;
    let config = saved_config().map_err(|e| ctx.bad_request(e))?;
    resolved_channels.sort_by_key(|c| {
        !config.agents.iter().any(|a| {
            a.id == c.role_id
                && a.channels.get(provider).and_then(|b| b.id.as_ref()) == Some(&c.channel_id)
        })
    });
    let channels_created = resolved_channels
        .iter()
        .filter(|mapping| mapping.resolution == ChannelResolutionKind::CreatedChannel)
        .count();
    let checkpoint_stage = |stage, partial| checkpoint(stage, partial, &resolved_channels);
    let mut completion_state = checkpoint_stage(OnboardingCompletionStage::ChannelsResolved, true)?;
    if channels_created > 0 {
        channel::targets(body, Some(&completion_state))
            .await
            .map_err(|error| {
                fail_and_persist_completion_state(&ctx, &root, &mut completion_state, error)
            })?;
    }
    let settings_report =
        persist_complete_filesystem_artifacts(&root, body, provider, &resolved_channels).map_err(
            |error| fail_and_persist_completion_state(&ctx, &root, &mut completion_state, error),
        )?;

    if !bindings_intact(&root, &resolved_channels) {
        return Err(fail_and_persist_completion_state(
            &ctx,
            &root,
            &mut completion_state,
            "Recheck the saved agent prompts and channel bindings before retrying".into(),
        ));
    }
    completion_state = checkpoint_stage(OnboardingCompletionStage::ArtifactsPersisted, true)?;

    persist_onboarding_pg(tx, body, provider, &resolved_channels)
        .await
        .map_err(|error| {
            fail_and_persist_completion_state(&ctx, &root, &mut completion_state, error)
        })?;

    completion_state = checkpoint_stage(OnboardingCompletionStage::Completed, false)?;
    if let Err(error) = clear_onboarding_draft(&root) {
        tracing::warn!("failed to clear onboarding draft after completion: {error}");
    }

    let checklist = vec![
        OnboardingCompletionChecklistItem {
            key: "channels",
            ok: true,
            label: "Discord 채널 준비 완료",
            detail: format!(
                "채널 {}개를 연결했어요(새로 만든 채널 {}개, 있던 채널 {}개).",
                resolved_channels.len(),
                channels_created,
                resolved_channels.len().saturating_sub(channels_created),
            ),
        },
        OnboardingCompletionChecklistItem {
            key: "settings",
            ok: true,
            label: "설정 저장 완료",
            detail: format!(
                "설정 파일, 인증 정보, 작업 폴더 {}개를 확인했어요.",
                resolved_channels.len()
            ),
        },
    ];

    let (status, mut response) =
        ctx.reply(StatusCode::OK, Some(&completion_state), None, Vec::new());
    response.agents_created = Some(count);
    response.channels_created = Some(channels_created);
    response.checklist = Some(checklist);
    response.artifacts = Some(OnboardingCompletionArtifacts {
        settings: settings_report,
        channel_mappings: completion_state.channels,
    });
    Ok((status, response))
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
            let (status, response) = validate_complete_request(&request(id), "claude")
                .err()
                .unwrap_or_else(|| panic!("unsafe agent id accepted: {id:?}"));
            assert_eq!(status, StatusCode::BAD_REQUEST);
            let response = serde_json::to_value(response).unwrap();
            assert_eq!(response["ok"], false);
            assert_eq!(response["provider"], "claude");
            assert_eq!(response["partial_apply"], false);
            assert_eq!(response["retry_recommended"], false);
            assert!(response["completion_state"].is_null());
            assert_eq!(response["rerun_policy"]["applied"], "reuse_existing");
            assert_eq!(response["rerun_policy"]["explicit"], false);
            assert!(response["error"].is_string());
            assert!(response.get("conflicts").is_none());
            assert!(response.get("agents_created").is_none());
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

#[cfg(test)]
mod role_map_retirement_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn onboarding_writers_persist_core_default_and_preserve_channel_hosts() {
        use crate::config::session_hosts;
        use crate::domain::host_observation::HostKind;
        use crate::services::session_host::{registry, thread_host};
        use std::os::unix::fs::PermissionsExt;

        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let hc = root.path().join("hc.sock");
        let rex = root.path().join("rex socket.sock");
        let _hc = root.set_value("HC_SOCKET", hc.to_str().unwrap());
        let uri = url::Url::from_file_path(&rex).unwrap();
        let _rex = root.set_value(
            "REX_SERVER",
            &uri.as_str().replacen("file://", "unix://", 1),
        );
        let binary = root.path().join("fake-core");
        std::fs::write(&binary, "#!/bin/sh\nexit 77\n").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let cli_id = 918734100002;
        let web_id = 918734100003;
        let cli = |dir: &Path, reconfigure, choice| {
            fixture::PrimaryBot {
                guild_id: "918734100000",
                token: "onboarding-fixture",
                provider: "claude",
                owner_id: None,
                engine: choice,
            }
            .write_config(
                dir,
                &[init::InitChannel {
                    id: cli_id.to_string(),
                    name: "cli".into(),
                    role: "cli".into(),
                }],
                &Default::default(),
                &crate::config::DatabaseConfig::default(),
                reconfigure,
            )
            .unwrap()
        };
        let read = |path: &Path| crate::config::load_from_path(path).unwrap();
        let missing = read(&cli(
            &root.path().join("missing"),
            false,
            engine_status().selected,
        ));
        assert_eq!(missing.session_hosts, Default::default());
        registry::use_core_binary_for_test(hc.clone(), binary.clone());
        registry::use_core_binary_for_test(root.path().join("hc"), binary.clone());
        let declined = read(&cli(
            &root.path().join("declined"),
            false,
            engine_status().selected,
        ));
        assert_eq!(declined.session_hosts, Default::default());
        std::fs::write(&binary, "#!/bin/sh\nexit 0\n").unwrap();
        let cli_dir = root.path().join("cli");
        let cli_file = cli(&cli_dir, false, engine_status().selected);
        let mut saved = read(&cli_file);
        let policy = |config: &crate::config::Config, channel| {
            let _guard = session_hosts::force_config_for_test(config);
            thread_host::parent_policy(channel)
        };
        let web_dir = root.path().join("web");
        let body: CompleteBody = serde_json::from_value(json!({
            "token": "onboarding-fixture", "guild_id": "918734100000", "channels": [], "engine": engine_status().selected
        }))
        .unwrap();
        write_agentdesk_config(
            &web_dir,
            &body,
            "codex",
            &[ResolvedChannelMapping {
                channel_id: web_id.to_string(),
                channel_name: "web".into(),
                requested_channel_name: "web".into(),
                role_id: "web".into(),
                kind: None,
                description: None,
                system_prompt: None,
                secretary_answers: None,
                created: false,
                resolution: ChannelResolutionKind::ProvidedId,
            }],
        )
        .unwrap();
        let web = read(&onboarding_config_path(&web_dir));
        let policies = [policy(&saved, cli_id), policy(&web, web_id)];
        for (config, policy) in [(&saved, &policies[0]), (&web, &policies[1])] {
            let thread_host::PolicyHost::Hosted { endpoint, .. } = policy else {
                panic!("CLI and web must select a host, got {policies:?}");
            };
            assert_eq!(endpoint.host, HostKind::HerdrCore);
            assert_eq!(endpoint.socket_path, hc);
            assert_eq!(
                config.cluster.instance_id.as_deref(),
                Some(endpoint.execution_node.as_str())
            );
        }
        for provider in [ProviderKind::Claude, ProviderKind::Codex] {
            assert!(registry::takes_turns(HostKind::HerdrCore, &provider));
        }

        registry::use_core_binary_for_test(rex.clone(), binary.clone());
        registry::use_core_binary_for_test(root.path().join("rex"), binary);
        let ambiguous = read(&cli(&root.path().join("ambiguous"), false, None));
        assert_eq!(ambiguous.session_hosts, Default::default());
        let reopened = read(&cli(&cli_dir, true, None));
        assert_eq!(reopened.session_hosts, saved.session_hosts);
        assert_eq!(reopened.cluster.instance_id, saved.cluster.instance_id);
        assert_eq!(policy(&reopened, cli_id), policies[0]);

        let core = &mut saved.session_hosts.herdr_core;
        let key = core.default_endpoint.take().unwrap();
        core.channels.insert(cli_id.to_string(), key);
        crate::config::save_to_path(&cli_file, &saved).unwrap();
        let no_hc = root.path().join("not-installed.sock");
        let _no_hc = root.set_value("HC_SOCKET", no_hc.to_str().unwrap());
        let reopened = read(&cli(&cli_dir, true, Some("rex")));
        let core = &reopened.session_hosts.herdr_core;
        assert_eq!(core, &saved.session_hosts.herdr_core);
        assert_eq!(reopened.cluster.instance_id, saved.cluster.instance_id);
        assert_eq!(policy(&reopened, cli_id), policies[0]);
        let rex_section = &reopened.session_hosts.rex;
        assert_eq!(
            rex_section.endpoints[rex_section.default_endpoint.as_ref().unwrap()].socket_path,
            rex
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_new_default_engine_survives_reload_and_leaves_existing_channels_alone() {
        use crate::config::session_hosts;
        use crate::domain::host_observation::HostKind;
        use crate::services::session_host::{registry, thread_host};
        use std::os::unix::fs::PermissionsExt;

        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let [hc, rex] = ["hc.sock", "rex.sock"].map(|name| root.path().join(name));
        let _hc = root.set_value("HC_SOCKET", hc.to_str().unwrap());
        let _rex = root.set_value("REX_SERVER", &format!("unix://{}", rex.display()));
        let binary = root.path().join("fake-core");
        std::fs::write(&binary, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        registry::use_core_binary_for_test(hc.clone(), binary.clone());
        registry::use_core_binary_for_test(root.path().join("hc"), binary.clone());
        let host = |config: &crate::config::Config, channel| {
            let _guard = session_hosts::force_config_for_test(config);
            match thread_host::parent_policy(channel) {
                thread_host::PolicyHost::Hosted { endpoint, .. } => endpoint.host,
                other => panic!("{other:?}"),
            }
        };
        let web = |id: u64, engine: Option<&str>| {
            let body: CompleteBody = serde_json::from_value(json!({
                "token": "onboarding-fixture", "guild_id": "918734100000", "channels": [],
                "engine": engine
            }))
            .unwrap();
            let mapping = ResolvedChannelMapping {
                channel_id: id.to_string(),
                channel_name: format!("room-{id}"),
                requested_channel_name: format!("room-{id}"),
                role_id: format!("role-{id}"),
                kind: None,
                description: None,
                system_prompt: None,
                secretary_answers: None,
                created: false,
                resolution: ChannelResolutionKind::ProvidedId,
            };
            write_agentdesk_config(root.path(), &body, "codex", &[mapping])?;
            crate::config::load_from_path(&onboarding_config_path(root.path()))
                .map_err(|e| e.to_string())
        };
        let [first, second, third] = [918734100011, 918734100012, 918734100013];
        assert!(web(first, Some("rex")).is_err());
        let agy_first: CompleteBody = serde_json::from_value(json!({
            "token": "onboarding-fixture", "guild_id": "918734100000", "channels": [],
            "engine": "hc"
        }))
        .unwrap();
        write_agentdesk_config(root.path(), &agy_first, "antigravity", &[]).unwrap();
        let saved = crate::config::load_from_path(&onboarding_config_path(root.path())).unwrap();
        assert_eq!(session_hosts::onboarding_default(&saved), Some("hc"));
        registry::use_core_binary_for_test(rex.clone(), binary.clone());
        registry::use_core_binary_for_test(root.path().join("rex"), binary);
        assert_eq!(
            host(&web(first, Some("rex")).unwrap(), first),
            HostKind::Rex
        );
        let switched = web(second, Some("hc")).unwrap();
        assert_eq!(host(&switched, first), HostKind::Rex);
        assert_eq!(host(&switched, second), HostKind::HerdrCore);
        assert_eq!(session_hosts::onboarding_default(&switched), Some("hc"));
        let kept = web(third, None).unwrap();
        assert_eq!(host(&kept, first), HostKind::Rex);
        assert_eq!(host(&kept, third), HostKind::HerdrCore);
    }

    #[test]
    fn init_saves_the_same_workspace_as_the_web_and_keeps_an_existing_one() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let id = "918734100021";
        let path = onboarding_config_path(root.path());
        let workspace = || {
            let config = crate::config::load_from_path(&path).unwrap();
            let channel = config.agents[0].channels.get("claude").unwrap();
            channel.workspace.clone()
        };
        let cli = || {
            fixture::PrimaryBot {
                guild_id: "918734100000",
                token: "onboarding-fixture",
                provider: "claude",
                owner_id: None,
                engine: None,
            }
            .write_config(
                root.path(),
                &[init::InitChannel {
                    id: id.into(),
                    name: "help".into(),
                    role: "helper".into(),
                }],
                &Default::default(),
                &crate::config::DatabaseConfig::default(),
                true,
            )
            .unwrap();
            workspace()
        };
        let web = || {
            let body: CompleteBody = serde_json::from_value(json!({
                "token": "onboarding-fixture", "guild_id": "918734100000", "channels": []
            }))
            .unwrap();
            let mapping = ResolvedChannelMapping {
                channel_id: id.into(),
                channel_name: "help".into(),
                requested_channel_name: "help".into(),
                role_id: "helper".into(),
                kind: None,
                description: None,
                system_prompt: None,
                secretary_answers: None,
                created: false,
                resolution: ChannelResolutionKind::ProvidedId,
            };
            write_agentdesk_config(root.path(), &body, "claude", &[mapping]).unwrap();
            workspace()
        };
        let created = cli();
        assert!(root.path().join("workspaces/helper").is_dir());
        std::fs::remove_file(&path).unwrap();
        assert_eq!(created, web());
        assert!(std::path::Path::new(&created.unwrap()).ends_with("workspaces/helper"));

        let mut config = crate::config::load_from_path(&path).unwrap();
        let agent = &mut config.agents[0];
        let mut channel = agent.channels.get("claude").unwrap().clone();
        channel.workspace = Some("/example/kept".into());
        agent.channels.insert("claude", channel);
        crate::config::save_to_path(&path, &config).unwrap();
        assert_eq!(cli().as_deref(), Some("/example/kept"));
        assert_eq!(web().as_deref(), Some("/example/kept"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn completion_reloads_secretary_kind_and_distinguishes_omission_from_general() {
        use crate::config::{AgentKind, SecretaryScope};

        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let path = onboarding_config_path(root.path());
        crate::config::test_env::assert_test_config_write_within_root(root.path(), &path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut initial = crate::config::Config::default();
        initial.discord.secretary_channels = vec!["911".into()];
        crate::config::save_to_path(&path, &initial).unwrap();

        let mut channel =
            json!({"role_id": "assistant", "channel_id": "237", "channel_name": "help"});
        let with_answers = |head: &str, name: &str, tail: &str| {
            let answers = [name, "", "한국어", "", ""].map(str::to_owned);
            format!("{head}{}{tail}", secretary::render(&answers))
        };
        let role_prompt = root.path().join("config/agents/assistant/IDENTITY.md");
        let edited = with_answers("사람이 고친 역할", "대장", "\n\n구역 아래 글\n");
        let by_hand = edited.replace("입니다.\n", "이다.\n");
        let chosen = (Some("secretary"), Some(AgentKind::Secretary));
        let named = |name| json!([name, "", "한국어", "", ""]);
        let blank = json!(["", "", "", "", ""]);
        let typed = || Some("새 역할".to_owned());
        let filled = with_answers("새 역할", "대장", "");
        for ((choice, expected), answers, before, after) in [
            ((None, None), named("대장"), None, typed()),
            (chosen, blank.clone(), None, typed()),
            (chosen, blank, Some(&filled), typed()),
            (
                chosen,
                named("대장"),
                None,
                Some(with_answers("새 역할", "대장", "")),
            ),
            (
                chosen,
                named("보스"),
                Some(&edited),
                Some(edited.replace("“대장”", "“보스”")),
            ),
            (
                chosen,
                json!([null, null, null, null, null]),
                Some(&edited),
                Some(edited.clone()),
            ),
            (chosen, named("보스"), Some(&by_hand), Some(by_hand.clone())),
            (
                (None, Some(AgentKind::Secretary)),
                named("보스"),
                Some(&edited),
                Some(edited.clone()),
            ),
            (
                (Some("general"), None),
                named("보스"),
                Some(&edited),
                Some(edited.clone()),
            ),
        ] {
            channel["system_prompt"] = json!("새 역할");
            channel["secretary_answers"] = answers;
            if let Some(before) = before {
                std::fs::write(&role_prompt, before).unwrap();
            } else if role_prompt.exists() {
                std::fs::remove_file(&role_prompt).unwrap();
            }
            if let Some(kind) = choice {
                channel["kind"] = json!(kind);
            } else {
                channel.as_object_mut().unwrap().remove("kind");
            }
            let body: CompleteBody = serde_json::from_value(json!({
                "token": "fixture", "guild_id": "813", "rerun_policy": "replace_existing",
                "channels": [&channel]
            }))
            .unwrap();
            assert!(validate_complete_request(&body, "claude").is_ok());
            let mapping = body.channels[0]
                .resolved("237", "help", ChannelResolutionKind::ProvidedId)
                .unwrap();
            persist_complete_filesystem_artifacts(root.path(), &body, "claude", &[mapping])
                .unwrap();
            let reloaded = crate::config::load_from_path(&path).unwrap();
            assert_eq!(reloaded.agents.len(), 1);
            assert_eq!(reloaded.agents[0].kind, expected);
            assert_eq!(
                reloaded.secretary_scope(237, Some("assistant")),
                expected.map(|_| SecretaryScope::Agent)
            );
            assert_eq!(
                reloaded.secretary_scope(911, None),
                Some(SecretaryScope::LegacyChannel)
            );
            assert_eq!(reloaded.secretary_scope(912, None), None);
            assert_eq!(std::fs::read_to_string(&role_prompt).ok(), after);
            let binding = crate::services::channel_roles::direct_role_binding(
                crate::domain::ids::ChannelId::new(237),
                Some("help"),
            );
            assert_eq!(Path::new(&binding.unwrap().prompt_file), role_prompt);
        }

        let duplicate: CompleteBody = serde_json::from_value(json!({
            "token": "fixture", "guild_id": "813", "channels": [
                channel, {"role_id": "assistant", "channel_id": "238", "channel_name": "elsewhere", "kind": "secretary"}
            ]
        })).unwrap();
        assert!(matches!(
            validate_complete_request(&duplicate, "claude"),
            Err((StatusCode::BAD_REQUEST, _))
        ));
        let mut ambiguous = crate::config::load_from_path(&path).unwrap();
        ambiguous.agents.push(ambiguous.agents[0].clone());
        assert!(
            init::onboarding_agent(
                &mut ambiguous,
                "assistant",
                "claude",
                Some(OnboardingAgentKind::Secretary)
            )
            .is_err()
        );
        assert!(ambiguous.agents.iter().all(|agent| agent.kind.is_none()));
    }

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
            kind: None,
            description: None,
            system_prompt: None,
            secretary_answers: None,
            created: false,
            resolution: ChannelResolutionKind::ProvidedId,
        }];
        let legacy = root.path().join("config/role_map.json");
        let report =
            persist_complete_filesystem_artifacts(root.path(), &body, "codex", &channels).unwrap();
        assert!(!legacy.exists(), "onboarding recreated the retired file");
        assert!(report.get("role_map_path").is_none());
        assert_eq!(report["workspace_count"], 1);
        let saved = crate::config::load_from_path(&path).unwrap();
        assert_eq!(saved.agents[0].id, "yaml-agent");
        assert_eq!(
            saved.agents[0].channels.get("codex").unwrap().id.as_deref(),
            Some("73490001")
        );
        std::fs::write(&legacy, "invalid JSON must stay untouched").unwrap();
        let report =
            persist_complete_filesystem_artifacts(root.path(), &body, "codex", &channels).unwrap();
        assert!(report.get("role_map_path").is_none());
        assert_eq!(
            std::fs::read_to_string(&legacy).unwrap(),
            "invalid JSON must stay untouched"
        );
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn agy_completion_uses_the_selected_core_for_acp() {
        use crate::services::session_host::registry::use_core_binary_for_test;
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let mut config = crate::config::Config::default();
        let path = onboarding_config_path(root.path());
        crate::config::test_env::assert_test_config_write_within_root(root.path(), &path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut body: CompleteBody = serde_json::from_value(json!({
            "token": "onboarding-fixture-token", "guild_id": "73490000",
            "channels": [{"channel_id":"73490001","channel_name":"yaml-agent-ag","role_id":"yaml-agent"}]
        }))
        .unwrap();
        let channel = &body.channels[0];
        let id = &channel.channel_id;
        let channels = [channel
            .resolved(id, &channel.channel_name, ChannelResolutionKind::ProvidedId)
            .unwrap()];
        for name in ["unassigned", "hc", "rex"] {
            config.cluster.instance_id = (name != "unassigned").then(|| "node-a".into());
            body.engine = matches!(name, "hc" | "rex").then(|| name.into());
            if body.engine.is_some() {
                use_core_binary_for_test(root.path().join(name), "/bin/true".into());
            }
            crate::config::save_to_path(&path, &config).unwrap();
            write_agentdesk_config(root.path(), &body, "antigravity", &channels).unwrap();
            let saved = saved_config().unwrap();
            assert!(saved.agy_acp.enabled);
            let _boot = crate::config::session_hosts::force_config_for_test(&saved);
            let endpoint = crate::config::session_hosts::core_endpoint(id.parse().unwrap());
            assert_eq!(endpoint.map(|at| at.host.label()), body.engine.as_deref());
        }
        let skip = serde_json::from_value(json!({"choice":"skip"})).unwrap();
        let reply = steps::first_reply(id, Some(skip), None).await.unwrap();
        let action = reply["action"].as_str().unwrap();
        assert!(action.contains("agentdesk onboarding --input -"));
        assert!(action.contains(r#"{"memory":{"choice":"connect""#));
        let memory = saved_config().unwrap().memory;
        assert_eq!(reply, steps::first_reply(id, None, memory).await.unwrap());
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
        let db_root = crate::config::TestRuntimeRootGuard::with_isolated_config();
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
            kind: None,
            description: None,
            system_prompt: None,
            secretary_answers: None,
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
        let body: CompleteBody = serde_json::from_value(json!({
            "token": "fixture", "guild_id": "73490000", "channels": []
        }))
        .unwrap();
        let stored = [
            ResolvedChannelMapping {
                channel_id: "73490002".to_string(),
                description: Some("old description".to_string()),
                system_prompt: Some("old prompt".to_string()),
                secretary_answers: None,
                ..channels[0].clone()
            },
            ResolvedChannelMapping {
                role_id: "db-owner".to_string(),
                ..channels[0].clone()
            },
        ];
        write_agentdesk_config(db_root.path(), &body, "claude", &stored).unwrap();
        persist_onboarding_pg(pool.begin().await.unwrap(), &body, "claude", &stored)
            .await
            .unwrap();
        let requested = [ResolvedChannelMapping {
            kind: Some(OnboardingAgentKind::Secretary),
            description: Some("new description".to_string()),
            system_prompt: Some("new prompt".to_string()),
            secretary_answers: None,
            ..channels[0].clone()
        }];
        let reused = collect_onboarding_conflicts_pg(
            &pool,
            root.path(),
            "codex",
            &requested,
            OnboardingRerunPolicy::ReuseExisting,
        )
        .await
        .unwrap();
        assert_eq!(
            reused,
            [
                "agent 'yaml-agent' already uses Discord channel '73490002' in DB; rerun_policy=reuse_existing refuses to replace it with '73490001'",
                "agent 'yaml-agent' already uses provider 'claude' in config DB state; rerun_policy=reuse_existing refuses to replace it with 'codex'",
                "agent 'yaml-agent' already has a different description in DB; rerun_policy=reuse_existing refuses to overwrite it",
                "agent 'yaml-agent' already has a different system prompt in DB; rerun_policy=reuse_existing refuses to overwrite it",
                "Discord channel '73490001' is already assigned to agent 'db-owner' in DB",
                "agent 'yaml-agent' already has a different kind; rerun_policy=reuse_existing refuses to overwrite it",
                "agent 'yaml-agent' already maps to a different channel in agentdesk.yaml; rerun_policy=reuse_existing refuses to replace it",
            ]
        );
        let replaced = collect_onboarding_conflicts_pg(
            &pool,
            root.path(),
            "codex",
            &requested,
            OnboardingRerunPolicy::ReplaceExisting,
        )
        .await
        .unwrap();
        assert_eq!(
            replaced,
            ["Discord channel '73490001' is already assigned to agent 'db-owner' in DB"]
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
            agents: serde_json::from_value(json!([
                {"id":"old"},
                {"id":"assistant","kind":"secretary"},
                {"id":"regular","kind":"general"}
            ]))
            .unwrap(),
            ..OnboardingDraft::default()
        };
        let mut wire = serde_json::to_value(draft).unwrap();
        wire["engine"] = json!("rex");
        let draft: OnboardingDraft = serde_json::from_value(wire).unwrap();
        save_onboarding_draft(root, &draft).unwrap();
        let loaded_draft = load_onboarding_draft(root).unwrap().unwrap();
        assert_eq!(loaded_draft.step, 3);
        assert_eq!(
            serde_json::to_value(&loaded_draft).unwrap()["engine"],
            "rex"
        );
        assert_eq!(loaded_draft.owner_id, "");
        assert_eq!(loaded_draft.agents, draft.agents);
        assert!(
            serde_json::to_value(&loaded_draft.agents[0])
                .unwrap()
                .get("kind")
                .is_none()
        );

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
            &[],
        );
        save_onboarding_completion_state(root, &completion).unwrap();
        let loaded_state = load_onboarding_completion_state(root).unwrap().unwrap();
        assert_eq!(loaded_state.request_fingerprint, "fp-1");
        assert_eq!(
            loaded_state.stage,
            OnboardingCompletionStage::ChannelsResolved
        );
        assert!(loaded_state.partial_apply);
        assert!(loaded_state.retry_recommended);
        assert!(loaded_state.last_error.is_none());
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
        assert_eq!(list_err, "Discord API 403 Forbidden while listing channels");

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
            "Discord API 400 Bad Request while creating channel 'ops'"
        );

        server.abort();
    }
}

#[cfg(any(test, feature = "test-support"))]
pub async fn save_existing_for_test(
    pool: &sqlx::PgPool,
    plan: CompletionPlan,
) -> Result<CompleteReply, CompleteReply> {
    let targets = plan
        .body
        .channels
        .iter()
        .map(|m| {
            m.resolved(
                &m.channel_id,
                &m.channel_name,
                ChannelResolutionKind::ProvidedId,
            )
            .unwrap()
        })
        .collect();
    save_completion(pool, plan, targets).await
}

#[cfg(any(test, feature = "test-support"))]
pub mod fixture {
    pub use super::init::InitChannel;
    use super::*;
    use crate::config::DatabaseConfig;
    use std::collections::BTreeMap;
    pub struct PrimaryBot<'a> {
        pub guild_id: &'a str,
        pub token: &'a str,
        pub provider: &'a str,
        pub owner_id: Option<&'a str>,
        pub engine: Option<&'a str>,
    }

    impl PrimaryBot<'_> {
        pub fn write_config(
            &self,
            root: &Path,
            channels: &[InitChannel],
            kinds: &BTreeMap<String, Option<OnboardingAgentKind>>,
            database: &DatabaseConfig,
            replace: bool,
        ) -> Result<PathBuf, String> {
            self.write_artifacts(root, channels, kinds, "test", database, replace)
                .map(|(_, path, _)| path)
        }
        pub fn write_artifacts(
            &self,
            root: &Path,
            channels: &[InitChannel],
            kinds: &BTreeMap<String, Option<OnboardingAgentKind>>,
            _: &str,
            database: &DatabaseConfig,
            _: bool,
        ) -> Result<(PathBuf, PathBuf, Option<PathBuf>), String> {
            let body:CompleteBody=serde_json::from_value(serde_json::json!({"token":self.token,"provider":self.provider,"guild_id":self.guild_id,"owner_id":self.owner_id,"engine":self.engine,"channels":[]})).unwrap();
            let mappings: Vec<_> = channels
                .iter()
                .map(|c| ResolvedChannelMapping {
                    role_id: c.role.clone(),
                    channel_id: c.id.clone(),
                    channel_name: c.name.clone(),
                    requested_channel_name: c.name.clone(),
                    kind: kinds.get(&c.role).copied().flatten(),
                    description: None,
                    system_prompt: None,
                    secretary_answers: None,
                    created: false,
                    resolution: ChannelResolutionKind::ProvidedId,
                })
                .collect();
            persist_complete_filesystem_artifacts(
                root,
                &CompleteBody {
                    database: Some(database.clone()),
                    ..body
                },
                self.provider,
                &mappings,
            )?;
            Ok((
                crate::runtime_layout::org_schema_path(root),
                onboarding_config_path(root),
                None,
            ))
        }
    }
}
