//! Agent CRUD handlers + system listing endpoints.
//! Extracted from mod.rs for #102.

mod agent_read;
use agent_read::{list_agents_pg, load_agent_pg};

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::postgres::PgRow;
use sqlx::{Postgres, QueryBuilder, Row};
use std::path::{Path as FsPath, PathBuf};

use super::{AppState, agents_setup};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::cluster::{node_registry, session_routing};
use crate::services::git::{GitCommand, GitCommandError};
use crate::services::observability::session_inventory::derive_visual_status;
use crate::services::pipeline_override::{PipelineOverrideError, PipelineOverrideService};
use crate::utils::input_validation::validate_agent_id;

// ── Query / Body structs ─────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub(super) struct CreateAgentBody {
    id: String,
    name: String,
    name_ko: Option<String>,
    provider: Option<String>,
    department: Option<String>,
    avatar_emoji: Option<String>,
    discord_channel_id: Option<String>,
    discord_channel_alt: Option<String>,
    discord_channel_cc: Option<String>,
    discord_channel_cdx: Option<String>,
}

macro_rules! __adk_probe_item_44_1 {
    ($__vis0:vis) => {
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
$__vis0 struct UpdateAgentBody {
    name: Option<String>,
    name_ko: Option<String>,
    provider: Option<String>,
    department: Option<String>,
    department_id: Option<String>,
    avatar_emoji: Option<String>,
    discord_channel_id: Option<String>,
    discord_channel_alt: Option<String>,
    discord_channel_cc: Option<String>,
    discord_channel_cdx: Option<String>,
    alias: Option<String>,
    cli_provider: Option<String>,
    sprite_number: Option<i64>,
    status: Option<String>,
    description: Option<String>,
    personality: Option<String>,
    system_prompt: Option<String>,
    #[serde(
        default,
        alias = "promptContent",
        alias = "prompt_md",
        alias = "promptMd"
    )]
    prompt_content: Option<String>,
    #[serde(default, alias = "autoCommit")]
    auto_commit: bool,
    #[serde(default, alias = "commitMessage")]
    commit_message: Option<String>,
    pipeline_config: Option<serde_json::Value>,
    #[serde(
        default,
        deserialize_with = "super::provider_auth_profiles::deserialize_auth_profile_patch"
    )]
    auth_profile: Option<serde_json::Value>,
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_44_1!(pub(super));
#[cfg(feature = "test-support")]
__adk_probe_item_44_1!(pub);

#[derive(Debug, Deserialize)]
pub(super) struct DuplicateAgentBody {
    #[serde(alias = "newRoleId", alias = "new_agent_id")]
    new_agent_id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    name_ko: Option<String>,
    #[serde(default)]
    department: Option<String>,
    #[serde(default, alias = "departmentId")]
    department_id: Option<String>,
    #[serde(default)]
    avatar_emoji: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default, alias = "channelId")]
    channel_id: Option<String>,
    #[serde(default)]
    skills: Vec<String>,
    #[serde(default)]
    dry_run: bool,
}

#[derive(Clone, Debug, Default)]
struct AgentManagementFields {
    prompt_path: Option<String>,
    prompt_content: Option<String>,
}

fn normalize_channel_field(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn merged_channel_values(
    discord_channel_id: Option<String>,
    discord_channel_alt: Option<String>,
    discord_channel_cc: Option<String>,
    discord_channel_cdx: Option<String>,
) -> (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    // New columns (_cc, _cdx) are authoritative; legacy (_id, _alt) are mirrors.
    // Resolve new columns first (fallback from legacy if absent), then mirror back.
    let discord_channel_cc = normalize_channel_field(discord_channel_cc)
        .or_else(|| normalize_channel_field(discord_channel_id));
    let discord_channel_cdx = normalize_channel_field(discord_channel_cdx)
        .or_else(|| normalize_channel_field(discord_channel_alt));
    let discord_channel_id = discord_channel_cc.clone();
    let discord_channel_alt = discord_channel_cdx.clone();
    (
        discord_channel_id,
        discord_channel_alt,
        discord_channel_cc,
        discord_channel_cdx,
    )
}

fn parse_pipeline_config_json(raw: Option<String>) -> Option<serde_json::Value> {
    raw.and_then(|value| serde_json::from_str::<serde_json::Value>(&value).ok())
}

fn pipeline_override_error(error: PipelineOverrideError) -> AppError {
    match error {
        PipelineOverrideError::BadRequest(error) => {
            AppError::bad_request(format!("invalid pipeline_config: {error}"))
        }
        PipelineOverrideError::NotFound(error) => AppError::not_found(error),
        PipelineOverrideError::Database(error) => {
            AppError::internal(error).with_code(ErrorCode::Database)
        }
    }
}

fn visual_status_fields(row: &PgRow, agent_status: Option<&str>) -> (String, String, String) {
    let session_status = row
        .try_get::<Option<String>, _>("current_session_status")
        .ok()
        .flatten();
    let last_tool_at = row
        .try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("current_last_tool_at")
        .ok()
        .flatten();
    let active_children = row
        .try_get::<Option<i32>, _>("current_active_children")
        .ok()
        .flatten()
        .unwrap_or(0);
    let status = session_status.as_deref().or(agent_status);
    let visual = derive_visual_status(status, last_tool_at, active_children, chrono::Utc::now());
    (
        visual.display(),
        visual.emoji().to_string(),
        visual.code().to_string(),
    )
}

fn clean_optional_text(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn agent_channel_for_provider<'a>(
    agent: &'a crate::config::AgentDef,
    provider: Option<&str>,
) -> Option<&'a crate::config::AgentChannel> {
    // Prefer the requested provider, then the registry's stable provider order.
    // Unknown keys remain in config for forward-compatible rolling deployments.
    // They are considered only after every currently supported provider binding.
    // BTreeMap ordering keeps that final forward-compatible fallback deterministic.
    let provider = provider
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(agent.provider.as_str());

    agent
        .channels
        .get(provider)
        .or_else(|| {
            crate::services::provider::supported_provider_ids()
                .into_iter()
                .find_map(|id| agent.channels.get(id))
        })
        .or_else(|| agent.channels.first_present().map(|(_, channel)| channel))
}

fn resolve_configured_path(runtime_root: &FsPath, raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(expanded) = crate::runtime_layout::expand_user_path(trimmed) {
        return expanded;
    }
    let path = PathBuf::from(trimmed);
    if path.is_absolute() {
        path
    } else {
        crate::runtime_layout::config_dir(runtime_root).join(path)
    }
}

fn default_prompt_path(runtime_root: &FsPath, agent_id: &str) -> PathBuf {
    crate::runtime_layout::managed_agents_root(runtime_root)
        .join(agent_id)
        .join("IDENTITY.md")
}

fn git_command_error_detail(error: &GitCommandError) -> String {
    let stderr = error.stderr_text();
    if stderr.is_empty() {
        error.to_string()
    } else {
        stderr
    }
}

fn resolve_agent_prompt_path(agent_id: &str, provider: Option<&str>) -> Option<PathBuf> {
    validate_agent_id(agent_id).ok()?;
    let runtime_root = crate::config::runtime_root()?;
    let config = crate::services::discord::agentdesk_config::load_agent_setup_config(&runtime_root)
        .ok()
        .map(|(config, _, _)| config);

    if let Some(config) = config
        && let Some(agent) = config.agents.iter().find(|agent| agent.id == agent_id)
        && let Some(path) = agent_channel_for_provider(agent, provider)
            .and_then(crate::config::AgentChannel::prompt_file)
    {
        return Some(resolve_configured_path(&runtime_root, &path));
    }

    Some(default_prompt_path(&runtime_root, agent_id))
}

fn load_agent_management_fields(agent_id: &str, provider: Option<&str>) -> AgentManagementFields {
    let prompt_path = resolve_agent_prompt_path(agent_id, provider);
    let prompt_content = prompt_path
        .as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok());

    AgentManagementFields {
        prompt_path: prompt_path.map(|path| path.display().to_string()),
        prompt_content,
    }
}

fn attach_management_fields(mut agent: Value, fields: AgentManagementFields) -> serde_json::Value {
    if let Some(object) = agent.as_object_mut() {
        object.insert(
            "prompt_path".to_string(),
            fields.prompt_path.map(Value::String).unwrap_or(Value::Null),
        );
        object.insert(
            "prompt_content".to_string(),
            fields
                .prompt_content
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
    }
    agent
}

macro_rules! __adk_probe_item_289_1 {
    ($__vis0:vis) => {
#[allow(clippy::result_large_err)]
$__vis0 async fn run_prompt_auto_commit(
    prompt_path: &FsPath,
    message: Option<&str>,
) -> Result<Value, String> {
    let repo_dir = prompt_path
        .parent()
        .ok_or_else(|| format!("prompt path '{}' has no parent", prompt_path.display()))?;
    let message = message
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("Update agent prompt from dashboard")
        .to_string();

    let add_repo = repo_dir.to_path_buf();
    let add_path = prompt_path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        GitCommand::new()
            .repo(&add_repo)
            .arg("--literal-pathspecs")
            .arg("add")
            .arg("--")
            .arg(&add_path)
            .run_output()
    })
    .await
    .map_err(|error| format!("git add prompt join failed: {error}"))?
    .map_err(|error| {
        format!(
            "git add prompt failed: {}",
            git_command_error_detail(&error)
        )
    })?;

    let commit_repo = repo_dir.to_path_buf();
    let commit_message = message.clone();
    let commit_path = prompt_path.to_path_buf();
    let commit = tokio::task::spawn_blocking(move || {
        GitCommand::new()
            .repo(&commit_repo)
            .arg("--literal-pathspecs")
            .arg("commit")
            .arg("-m")
            .arg(&commit_message)
            .arg("--only")
            .arg("--")
            .arg(&commit_path)
            .run_output()
    })
    .await
    .map_err(|error| format!("git commit prompt join failed: {error}"))?
    .map_err(|error| {
        format!(
            "git commit prompt failed: {}",
            git_command_error_detail(&error)
        )
    })?;

    Ok(json!({
        "message": message,
        "stdout": String::from_utf8_lossy(&commit.stdout).trim(),
    }))
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_289_1!();
#[cfg(feature = "test-support")]
__adk_probe_item_289_1!(pub);

async fn write_prompt_if_changed(
    agent_id: &str,
    provider: Option<&str>,
    content: &str,
    auto_commit: bool,
    commit_message: Option<&str>,
) -> Result<Value, String> {
    let prompt_path = resolve_agent_prompt_path(agent_id, provider)
        .ok_or_else(|| "AGENTDESK runtime root could not be resolved".to_string())?;
    write_prompt_at_path_if_changed(&prompt_path, content, auto_commit, commit_message).await
}

macro_rules! __adk_probe_item_364_1 {
    ($__vis0:vis) => {
$__vis0 async fn write_prompt_at_path_if_changed(
    prompt_path: &FsPath,
    content: &str,
    auto_commit: bool,
    commit_message: Option<&str>,
) -> Result<Value, String> {
    let existing = std::fs::read_to_string(prompt_path).ok();
    if existing.as_deref() == Some(content) {
        return Ok(json!({
            "changed": false,
            "path": prompt_path.display().to_string(),
            "auto_commit": Value::Null,
        }));
    }
    if let Some(parent) = prompt_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create prompt dir '{}': {error}", parent.display()))?;
    }
    std::fs::write(prompt_path, content)
        .map_err(|error| format!("write prompt '{}': {error}", prompt_path.display()))?;
    let auto_commit_result = if auto_commit {
        match run_prompt_auto_commit(prompt_path, commit_message).await {
            Ok(value) => value,
            Err(error) => json!({ "error": error }),
        }
    } else {
        Value::Null
    };
    Ok(json!({
        "changed": true,
        "path": prompt_path.display().to_string(),
        "auto_commit": auto_commit_result,
    }))
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_364_1!();
#[cfg(feature = "test-support")]
__adk_probe_item_364_1!(pub);

// ── Handlers ─────────────────────────────────────────────────────

pub(super) async fn list_agents(
    State(state): State<AppState>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    if let Some(pool) = state.pg_pool_ref() {
        let agents = list_agents_pg(pool).await.unwrap_or_default();
        return Ok((StatusCode::OK, Json(json!({ "agents": agents }))));
    }

    Err(AppError::new(
        StatusCode::OK,
        ErrorCode::Database,
        "postgres pool unavailable",
    ))
}

macro_rules! __adk_probe_item_416_1 {
    ($__vis0:vis) => {
$__vis0 async fn get_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    if let Some(pool) = state.pg_pool_ref() {
        return match load_agent_pg(pool, &id).await {
            Ok(Some(agent)) => Ok((StatusCode::OK, Json(json!({ "agent": agent })))),
            Ok(None) => Err(AppError::new(
                StatusCode::OK,
                ErrorCode::NotFound,
                "agent not found",
            )),
            Err(error) => Err(AppError::new(StatusCode::OK, ErrorCode::Database, error)),
        };
    }

    Err(AppError::new(
        StatusCode::OK,
        ErrorCode::Database,
        "postgres pool unavailable",
    ))
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_416_1!(pub(super));
#[cfg(feature = "test-support")]
__adk_probe_item_416_1!(pub);

macro_rules! __adk_probe_item_439_1 {
    ($__vis0:vis) => {
$__vis0 async fn create_agent(
    State(state): State<AppState>,
    Json(body): Json<CreateAgentBody>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let mut body = body;
    body.id = body.id.trim().to_string();
    validate_agent_id(&body.id).map_err(AppError::bad_request)?;
    if let Some(pool) = state.pg_pool_ref() {
        let (discord_channel_id, discord_channel_alt, discord_channel_cc, discord_channel_cdx) =
            merged_channel_values(
                body.discord_channel_id.clone(),
                body.discord_channel_alt.clone(),
                body.discord_channel_cc.clone(),
                body.discord_channel_cdx.clone(),
            );

        if let Err(error) = sqlx::query(
            "INSERT INTO agents (
                id, name, name_ko, provider, department, avatar_emoji,
                discord_channel_id, discord_channel_alt, discord_channel_cc, discord_channel_cdx
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(&body.id)
        .bind(&body.name)
        .bind(&body.name_ko)
        .bind(&body.provider)
        .bind(&body.department)
        .bind(&body.avatar_emoji)
        .bind(&discord_channel_id)
        .bind(&discord_channel_alt)
        .bind(&discord_channel_cc)
        .bind(&discord_channel_cdx)
        .execute(pool)
        .await
        {
            return Err(AppError::internal(format!("{error}")).with_code(ErrorCode::Database));
        }

        return match load_agent_pg(pool, &body.id).await {
            Ok(Some(agent)) => {
                // #2050 P1 finding 1 — broadcast agent_created so other dashboards
                // refresh their agent rosters without a manual reload.
                crate::eventbus::emit_event(
                    &state.broadcast_tx,
                    "agent_created",
                    json!({ "id": body.id, "agent": agent }),
                );
                Ok((StatusCode::CREATED, Json(json!({"agent": agent}))))
            }
            Ok(None) => Err(
                AppError::internal("agent insert succeeded but readback failed")
                    .with_code(ErrorCode::Database),
            ),
            Err(error) => Err(AppError::internal(error).with_code(ErrorCode::Database)),
        };
    }

    Err(AppError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::Database,
        "postgres pool unavailable",
    ))
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_439_1!(pub(super));
#[cfg(feature = "test-support")]
__adk_probe_item_439_1!(pub);

macro_rules! __adk_probe_item_504_1 {
    ($__vis0:vis) => {
#[allow(clippy::type_complexity)]
$__vis0 async fn update_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<UpdateAgentBody>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    if let Some(pool) = state.pg_pool_ref() {
        let mut updated_any = false;
        let channel_patch_requested = body.discord_channel_id.is_some()
            || body.discord_channel_alt.is_some()
            || body.discord_channel_cc.is_some()
            || body.discord_channel_cdx.is_some();

        let existing_channels: Option<(
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        )> = if channel_patch_requested {
            match sqlx::query(
                "SELECT discord_channel_id, discord_channel_alt, discord_channel_cc, discord_channel_cdx
                 FROM agents
                 WHERE id = $1",
            )
            .bind(&id)
            .fetch_optional(pool)
            .await
            {
                Ok(Some(row)) => Some((
                    row.try_get("discord_channel_id").ok().flatten(),
                    row.try_get("discord_channel_alt").ok().flatten(),
                    row.try_get("discord_channel_cc").ok().flatten(),
                    row.try_get("discord_channel_cdx").ok().flatten(),
                )),
                Ok(None) => return Err(AppError::not_found("agent not found")),
                Err(error) => {
                    return Err(AppError::internal(format!("{error}")).with_code(ErrorCode::Database));
                }
            }
        } else {
            None
        };

        let mut builder = QueryBuilder::<Postgres>::new("UPDATE agents SET ");
        let mut separated = builder.separated(", ");

        if let Some(ref name) = body.name {
            updated_any = true;
            separated.push("name = ").push_bind_unseparated(name);
        }
        if let Some(ref name_ko) = body.name_ko {
            updated_any = true;
            separated.push("name_ko = ").push_bind_unseparated(name_ko);
        }
        if let Some(ref provider) = body.provider {
            updated_any = true;
            separated
                .push("provider = ")
                .push_bind_unseparated(provider);
        }
        if body.provider.is_none()
            && let Some(ref provider) = body.cli_provider
        {
            updated_any = true;
            separated
                .push("provider = ")
                .push_bind_unseparated(provider);
        }
        let dept_value = body.department_id.as_ref().or(body.department.as_ref());
        if let Some(department) = dept_value {
            updated_any = true;
            separated
                .push("department = ")
                .push_bind_unseparated(department);
        }
        if let Some(ref avatar_emoji) = body.avatar_emoji {
            updated_any = true;
            separated
                .push("avatar_emoji = ")
                .push_bind_unseparated(avatar_emoji);
        }
        if let Some(sprite_number) = body.sprite_number {
            updated_any = true;
            separated
                .push("sprite_number = ")
                .push_bind_unseparated(sprite_number);
        }
        if let Some(ref status) = body.status {
            updated_any = true;
            separated.push("status = ").push_bind_unseparated(status);
        }
        if let Some(ref description) = body.description {
            updated_any = true;
            separated
                .push("description = ")
                .push_bind_unseparated(description);
        }
        let system_prompt = body.system_prompt.as_ref().or(body.personality.as_ref());
        if let Some(system_prompt) = system_prompt {
            updated_any = true;
            separated
                .push("system_prompt = ")
                .push_bind_unseparated(system_prompt);
        }
        if channel_patch_requested {
            let existing_channels = existing_channels.expect("existing channel lookup");
            let (discord_channel_id, discord_channel_alt, discord_channel_cc, discord_channel_cdx) =
                merged_channel_values(
                    body.discord_channel_id.clone().or(existing_channels.0),
                    body.discord_channel_alt.clone().or(existing_channels.1),
                    body.discord_channel_cc.clone().or(existing_channels.2),
                    body.discord_channel_cdx.clone().or(existing_channels.3),
                );
            updated_any = true;
            separated
                .push("discord_channel_id = ")
                .push_bind_unseparated(discord_channel_id);
            separated
                .push("discord_channel_alt = ")
                .push_bind_unseparated(discord_channel_alt);
            separated
                .push("discord_channel_cc = ")
                .push_bind_unseparated(discord_channel_cc);
            separated
                .push("discord_channel_cdx = ")
                .push_bind_unseparated(discord_channel_cdx);
        }
        if let Some(ref pipeline_config) = body.pipeline_config {
            updated_any = true;
            if pipeline_config.is_null() {
                let service = PipelineOverrideService::new(pool);
                if let Err(error) = service.validate_agent_pipeline_config(&id, None).await {
                    return Err(pipeline_override_error(error));
                }
                separated.push("pipeline_config = NULL");
            } else {
                let pipeline_text = pipeline_config.to_string();
                let service = PipelineOverrideService::new(pool);
                if let Err(error) = service
                    .validate_agent_pipeline_config(&id, Some(pipeline_config))
                    .await
                {
                    return Err(pipeline_override_error(error));
                }
                separated
                    .push("pipeline_config = ")
                    .push_bind_unseparated(pipeline_text)
                    .push_unseparated("::jsonb");
            }
        }

        let prompt_result = if let Some(ref prompt_content) = body.prompt_content {
            let exists = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM agents WHERE id = $1")
                .bind(&id)
                .fetch_one(pool)
                .await
                .map_err(|error| format!("{error}"));
            match exists {
                Ok(0) => return Err(AppError::not_found("agent not found")),
                Ok(_) => match write_prompt_if_changed(
                    &id,
                    body.provider.as_deref().or(body.cli_provider.as_deref()),
                    prompt_content,
                    body.auto_commit,
                    body.commit_message.as_deref(),
                )
                .await
                {
                    Ok(result) => Some(result),
                    Err(error) => {
                        return Err(AppError::internal(error).with_code(ErrorCode::Config));
                    }
                },
                Err(error) => {
                    return Err(AppError::internal(error).with_code(ErrorCode::Database));
                }
            }
        } else {
            None
        };

        let auth_profile_requested = body.auth_profile.is_some();
        if !updated_any && prompt_result.is_none() && !auth_profile_requested {
            return Err(AppError::bad_request("no fields to update"));
        }

        if updated_any {
            separated.push("updated_at = NOW()");
            builder.push(" WHERE id = ").push_bind(&id);

            match builder.build().execute(pool).await {
                Ok(result) if result.rows_affected() == 0 => {
                    return Err(AppError::not_found("agent not found"));
                }
                Ok(_) => {}
                Err(error) => {
                    return Err(
                        AppError::internal(format!("{error}")).with_code(ErrorCode::Database)
                    );
                }
            }
        }

        if let Some(ref auth_profile) = body.auth_profile {
            super::provider_auth_profiles::apply_agent_auth_profile_patch(&id, auth_profile)?;
        }

        return match load_agent_pg(pool, &id).await {
            Ok(Some(agent)) => Ok((
                StatusCode::OK,
                Json(json!({"agent": agent, "prompt": prompt_result})),
            )),
            Ok(None) => Err(
                AppError::internal("agent update succeeded but readback failed")
                    .with_code(ErrorCode::Database),
            ),
            Err(error) => Err(AppError::internal(error).with_code(ErrorCode::Database)),
        };
    }

    Err(AppError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::Database,
        "postgres pool unavailable",
    ))
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_504_1!(pub(super));
#[cfg(feature = "test-support")]
__adk_probe_item_504_1!(pub);

async fn load_duplicate_source_pg(
    pool: &sqlx::PgPool,
    source_id: &str,
) -> Result<Option<Value>, String> {
    load_agent_pg(pool, source_id).await
}

macro_rules! __adk_probe_item_737_1 {
    ($__vis0:vis) => {
$__vis0 fn update_duplicate_config_metadata(
    new_agent_id: &str,
    name: Option<&str>,
    name_ko: Option<&str>,
    department: Option<&str>,
    avatar_emoji: Option<&str>,
) -> Result<(), String> {
    let Some(runtime_root) = crate::config::runtime_root() else {
        return Ok(());
    };
    let (mut config, path, _) =
        crate::services::discord::agentdesk_config::load_agent_setup_config(&runtime_root)?;
    let Some(agent) = config
        .agents
        .iter_mut()
        .find(|agent| agent.id == new_agent_id)
    else {
        return Ok(());
    };
    if let Some(name) = name {
        agent.name = name.to_string();
    }
    agent.name_ko = name_ko.map(str::to_string);
    agent.department = department.map(str::to_string);
    agent.avatar_emoji = avatar_emoji.map(str::to_string);
    crate::config::save_to_path(&path, &config)
        .map_err(|error| format!("write config '{}': {error}", path.display()))
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_737_1!();
#[cfg(feature = "test-support")]
__adk_probe_item_737_1!(pub);

macro_rules! __adk_probe_item_766_1 {
    ($__vis0:vis) => {
$__vis0 async fn duplicate_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<DuplicateAgentBody>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let new_agent_id = body.new_agent_id.trim().to_string();
    validate_agent_id(&new_agent_id).map_err(AppError::bad_request)?;
    let Some(channel_id) = clean_optional_text(body.channel_id.clone()) else {
        return Err(AppError::bad_request("channel_id is required"));
    };

    let source = if let Some(pool) = state.pg_pool_ref() {
        match load_duplicate_source_pg(pool, &id).await {
            Ok(Some(agent)) => agent,
            Ok(None) => return Err(AppError::not_found("agent not found")),
            Err(error) => return Err(AppError::internal(error).with_code(ErrorCode::Database)),
        }
    } else {
        return Err(AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Database,
            "postgres pool unavailable",
        ));
    };

    let provider = clean_optional_text(body.provider.clone())
        .or_else(|| {
            source
                .get("provider")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "claude".to_string());
    let prompt_path = source
        .get("prompt_path")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            resolve_agent_prompt_path(&id, Some(&provider)).map(|path| path.display().to_string())
        });
    let Some(prompt_template_path) = prompt_path else {
        return Err(
            AppError::internal("source prompt path could not be resolved")
                .with_code(ErrorCode::Config),
        );
    };

    let setup_body = agents_setup::AgentSetupBody {
        agent_id: new_agent_id.clone(),
        channel_id,
        provider: provider.clone(),
        prompt_template_path,
        skills: body.skills.clone(),
        dry_run: body.dry_run,
    };
    let (setup_status, Json(setup_json)) =
        agents_setup::setup_agent(State(state.clone()), Json(setup_body)).await;
    if body.dry_run || !setup_status.is_success() {
        return Ok((
            setup_status,
            Json(json!({
                "ok": setup_status.is_success(),
                "duplicate": true,
                "source_agent_id": id,
                "new_agent_id": new_agent_id,
                "setup": setup_json,
            })),
        ));
    }

    let name = clean_optional_text(body.name.clone())
        .or_else(|| {
            source
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| new_agent_id.clone());
    let name_ko = clean_optional_text(body.name_ko.clone()).or_else(|| {
        source
            .get("name_ko")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    let department = clean_optional_text(body.department_id.clone())
        .or_else(|| clean_optional_text(body.department.clone()))
        .or_else(|| {
            source
                .get("department_id")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    let avatar_emoji = clean_optional_text(body.avatar_emoji.clone()).or_else(|| {
        source
            .get("avatar_emoji")
            .and_then(Value::as_str)
            .map(str::to_string)
    });

    let Some(pool) = state.pg_pool_ref() else {
        return Err(AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Database,
            "postgres pool unavailable",
        ));
    };
    if let Err(error) = sqlx::query(
        "UPDATE agents
            SET name = $2, name_ko = $3, department = $4, avatar_emoji = $5, updated_at = NOW()
          WHERE id = $1",
    )
    .bind(&new_agent_id)
    .bind(&name)
    .bind(&name_ko)
    .bind(&department)
    .bind(&avatar_emoji)
    .execute(pool)
    .await
    {
        return Err(
            AppError::internal(format!("update duplicate metadata: {error}"))
                .with_code(ErrorCode::Database),
        );
    }

    if let Err(error) = update_duplicate_config_metadata(
        &new_agent_id,
        Some(&name),
        name_ko.as_deref(),
        department.as_deref(),
        avatar_emoji.as_deref(),
    ) {
        return Err(AppError::internal(error).with_code(ErrorCode::Config));
    }

    let agent = load_agent_pg(pool, &new_agent_id)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| json!({"id": new_agent_id}));

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "ok": true,
            "duplicate": true,
            "source_agent_id": id,
            "new_agent_id": new_agent_id,
            "setup": setup_json,
            "agent": agent,
        })),
    ))
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_766_1!(pub(super));
#[cfg(feature = "test-support")]
__adk_probe_item_766_1!(pub);

macro_rules! __adk_probe_item_920_1 {
    ($__vis0:vis) => {
$__vis0 async fn delete_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    if let Some(pool) = state.pg_pool_ref() {
        match sqlx::query("DELETE FROM agents WHERE id = $1")
            .bind(&id)
            .execute(pool)
            .await
        {
            Ok(result) if result.rows_affected() == 0 => {
                return Err(AppError::not_found("agent not found"));
            }
            Ok(_) => {
                // #2050 P1 finding 1 — broadcast agent_deleted to other dashboards.
                crate::eventbus::emit_event(
                    &state.broadcast_tx,
                    "agent_deleted",
                    json!({ "id": id }),
                );
                return Ok((StatusCode::OK, Json(json!({"ok": true}))));
            }
            Err(error) => {
                return Err(AppError::internal(format!("{error}")).with_code(ErrorCode::Database));
            }
        }
    }

    Err(AppError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::Database,
        "postgres pool unavailable",
    ))
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_920_1!(pub(super));
#[cfg(feature = "test-support")]
__adk_probe_item_920_1!(pub);

#[derive(Deserialize)]
pub(super) struct ListSessionsQuery {
    restart_gate: Option<String>,
}

pub(super) async fn list_sessions(
    State(state): State<AppState>,
    Query(query): Query<ListSessionsQuery>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let Some(pool) = state.pg_pool_ref() else {
        return Err(AppError::new(
            StatusCode::OK,
            ErrorCode::Database,
            "postgres pool unavailable",
        ));
    };
    let rows = match sqlx::query(
        "SELECT id, session_key, instance_id, agent_id, provider, status, active_dispatch_id, channel_id,
                model, tokens, cwd, to_char(last_heartbeat, 'YYYY-MM-DD HH24:MI:SS') AS last_heartbeat
         FROM sessions
         WHERE status IN ('connected', 'turn_active', 'awaiting_bg', 'awaiting_user', 'idle', 'working')
         ORDER BY id",
    )
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            return Err(AppError::new(
                StatusCode::OK,
                ErrorCode::Database,
                format!("query failed: {error}"),
            ));
        }
    };
    let worker_nodes =
        match node_registry::list_worker_nodes(pool, state.config.cluster.lease_ttl_secs.max(1))
            .await
        {
            Ok(nodes) => nodes,
            Err(error) => {
                tracing::warn!("failed to list worker nodes for session owner routing: {error}");
                Vec::new()
            }
        };
    let local_instance_id = state.cluster_instance_id.as_deref();
    let mut sessions: Vec<_> = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.try_get::<i64, _>("id").unwrap_or(0),
                "session_key": row.try_get::<Option<String>, _>("session_key").ok().flatten(),
                "instance_id": row.try_get::<Option<String>, _>("instance_id").ok().flatten(),
                "agent_id": row.try_get::<Option<String>, _>("agent_id").ok().flatten(),
                "provider": row.try_get::<Option<String>, _>("provider").ok().flatten(),
                "status": row.try_get::<Option<String>, _>("status").ok().flatten(),
                "active_dispatch_id": row.try_get::<Option<String>, _>("active_dispatch_id").ok().flatten(),
                "model": row.try_get::<Option<String>, _>("model").ok().flatten(),
                "tokens": row.try_get::<i64, _>("tokens").unwrap_or(0),
                "cwd": row.try_get::<Option<String>, _>("cwd").ok().flatten(),
                "last_heartbeat": row.try_get::<Option<String>, _>("last_heartbeat").ok().flatten(),
            })
        })
        .collect();
    session_routing::enrich_session_owner_routing(&mut sessions, local_instance_id, &worker_nodes);
    if query.restart_gate.as_deref() == Some("1") {
        for (session, row) in sessions.iter_mut().zip(&rows) {
            let channel = row
                .try_get::<Option<String>, _>("channel_id")
                .ok()
                .flatten();
            let key = session["session_key"].as_str().unwrap_or_default();
            let name = crate::domain::session_identity::tmux_name_from_session_key(key);
            let local_tmux = if session["owner"]["is_local"] == true
                && session["status"] == "turn_active"
                && let Some(name) = name
            {
                crate::services::discord::admin_host_guard::row_is_legacy_tmux(
                    pool,
                    session["provider"].as_str(),
                    channel.as_deref(),
                    key,
                    &name,
                )
                .await
            } else {
                false
            };
            session["channel_id"] = json!(channel);
            session["restart_gate_local_tmux"] = json!(local_tmux);
        }
    }

    Ok((StatusCode::OK, Json(json!({ "sessions": sessions }))))
}

pub(super) async fn list_policies(State(state): State<AppState>) -> Json<serde_json::Value> {
    let policies = state.engine.list_policies();
    let items: Vec<serde_json::Value> = policies
        .into_iter()
        .map(|p| {
            json!({
                "name": p.name,
                "file": p.file,
                "priority": p.priority,
                "hooks": p.hooks,
            })
        })
        .collect();
    Json(json!({ "policies": items }))
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", macro_export)]
macro_rules! __adk_upper_server_routes_agents_crud_restart_gate_tests {
    () => {
#[cfg(all(test, unix))]
mod restart_gate_tests {
    use super::*;
    use crate::services::discord::host_defer_gate::tests::{Case, ScriptedTmux, postgres};
    use crate::services::discord::host_teardown_gate::test_support::{
        Stored, busy_turn, inflight_needing_backfill,
    };
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;

    struct ProcessRegistration(String);
    impl Drop for ProcessRegistration {
        fn drop(&mut self) {
            crate::services::session_backend::remove_process_session(&self.0);
        }
    }

    async fn get(app: &Router, uri: &str) -> Vec<u8> {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap()
            .to_vec()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn restart_gate_projection_preserves_default_bytes_and_non_tmux_rows_pg() {
        let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let tmux = ScriptedTmux::install();
        let (db, pool) = postgres().await;
        let config = crate::config::Config::default();
        let engine = crate::ke_engine_test_host::policy_engine(&config).unwrap();
        let broadcast_tx = crate::eventbus::new_broadcast();
        let batch_buffer = crate::eventbus::spawn_batch_flusher(broadcast_tx.clone());
        let state = AppState {
            pg_pool: Some(pool.clone()),
            engine,
            config: std::sync::Arc::new(config),
            broadcast_tx,
            batch_buffer,
            health_registry: None,
            cluster_instance_id: Some("test-node".into()),
        };
        let app = super::super::domains::runtime::router(state.clone()).with_state(state);
        let key = "old-host:AgentDesk-claude-default-7770";
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO sessions (session_key, instance_id, provider, status, tokens, cwd, last_heartbeat)
             VALUES ($1, 'test-node', 'claude', 'turn_active', 7, '/tmp/i7770', NULL) RETURNING id"
        ).bind(key).fetch_one(&pool).await.unwrap();
        let expected = json!({"sessions": [{
            "id": id, "session_key": key, "instance_id": "test-node", "agent_id": null,
            "provider": "claude", "status": "turn_active", "active_dispatch_id": null,
            "model": null, "tokens": 7, "cwd": "/tmp/i7770", "last_heartbeat": null,
            "owner": {"instance_id": "test-node", "scope": "local", "is_local": true,
                      "node_status": null, "api_base_url": null, "routable": false, "reason": null}
        }]});
        let default_bytes = get(&app, "/sessions").await;
        assert_eq!(default_bytes, serde_json::to_vec(&expected).unwrap());
        for uri in ["/sessions?restart_gate=0", "/sessions?restart_gate=true"] {
            assert_eq!(get(&app, uri).await, default_bytes);
        }
        let mut opted: Value =
            serde_json::from_slice(&get(&app, "/sessions?restart_gate=1").await).unwrap();
        assert_eq!(opted["sessions"][0]["restart_gate_local_tmux"], true);
        assert!(opted["sessions"][0]["channel_id"].is_null());
        let row = opted["sessions"][0].as_object_mut().unwrap();
        row.remove("restart_gate_local_tmux");
        row.remove("channel_id");
        assert_eq!(opted, expected);

        let mut keys = Vec::new();
        for (offset, (label, stored, marker)) in [
            ("tmux", Stored::Legacy, None),
            ("herdr", Stored::Hosted, None),
            ("future", Stored::Future, None),
            ("process-marker", Stored::Legacy, Some("process")),
            ("unknown-marker", Stored::Legacy, Some("future")),
            ("process-runtime", Stored::Legacy, None),
            ("process-registry", Stored::Legacy, None),
            ("remote", Stored::Legacy, None),
        ]
        .into_iter()
        .enumerate()
        {
            let channel = 7_770_100 + offset as u64;
            let name = format!("AgentDesk-claude-{label}-7770");
            let key = format!("claude/hash/old-host:{name}");
            Case::Stored(stored).seed(&pool, &key, &name, channel).await;
            let node = if label == "remote" {
                "remote-node"
            } else {
                "test-node"
            };
            sqlx::query(
                "UPDATE sessions SET status='turn_active', instance_id=$2 WHERE session_key=$1",
            )
            .bind(&key)
            .bind(node)
            .execute(&pool)
            .await
            .unwrap();
            if let Some(marker) = marker {
                std::fs::write(
                    crate::services::tmux_common::session_temp_path(&name, "host_kind"),
                    marker,
                )
                .unwrap();
            }
            keys.push((label, key, name, channel));
        }
        let (_, _, registry_name, _) = keys
            .iter()
            .find(|(label, ..)| *label == "process-registry")
            .unwrap();
        let alive = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        crate::services::session_backend::insert_process_session(
            registry_name,
            crate::services::session_backend::SessionHandle::TestProcess {
                pid: 424_242,
                alive: alive.clone(),
            },
        );
        let _registration = ProcessRegistration(registry_name.clone());
        let (_, _, name, channel) = keys
            .iter()
            .find(|(label, ..)| *label == "process-runtime")
            .unwrap();
        let shared =
            crate::services::discord::host_teardown_fixture_test_host::shared_on(&pool).await;
        let _token = busy_turn(
            &shared,
            poise::serenity_prelude::ChannelId::new(*channel),
            name,
        )
        .await;
        let path = inflight_needing_backfill(poise::serenity_prelude::ChannelId::new(*channel));
        let mut raw: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        raw["runtime_kind"] = json!("process_backend");
        std::fs::write(&path, raw.to_string()).unwrap();
        let before = std::fs::read(&path).unwrap();
        let mut direct_rows = Vec::new();
        for (offset, (provider, label)) in [
            ("gemini", "gemini-direct"),
            ("claude", "claude-fresh-direct"),
        ]
        .into_iter()
        .enumerate()
        {
            let channel = 7_770_200 + offset as u64;
            let name = format!("AgentDesk-{provider}-{label}-7770");
            let key = format!("{provider}/hash/old-host:{name}");
            Case::Stored(Stored::Legacy)
                .seed(&pool, &key, &name, channel)
                .await;
            sqlx::query(
                "UPDATE sessions SET status='turn_active', instance_id='test-node', provider=$2
                 WHERE session_key=$1",
            )
            .bind(&key)
            .bind(provider)
            .execute(&pool)
            .await
            .unwrap();
            let mut direct = raw.clone();
            direct["provider"] = json!(provider);
            direct["channel_id"] = json!(channel);
            direct["session_key"] = json!(key);
            direct["tmux_session_name"] = Value::Null;
            direct["runtime_kind"] = Value::Null;
            direct.as_object_mut().unwrap().remove("host_locator");
            direct["user_msg_id"] = json!(channel + 1);
            direct["finalizer_turn_id"] = json!(channel + 1);
            let direct_path = path
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join(provider)
                .join(format!("{channel}.json"));
            std::fs::create_dir_all(direct_path.parent().unwrap()).unwrap();
            let bytes = serde_json::to_vec(&direct).unwrap();
            std::fs::write(&direct_path, &bytes).unwrap();
            assert!(crate::services::session_backend::process_session_pid(&name).is_none());
            direct_rows.push((label, key, direct_path, bytes));
        }
        let default_before = get(&app, "/sessions").await;
        let opted: Value =
            serde_json::from_slice(&get(&app, "/sessions?restart_gate=1").await).unwrap();
        let rows = opted["sessions"].as_array().unwrap();
        for (label, key, direct_path, bytes) in &direct_rows {
            let row = rows.iter().find(|row| row["session_key"] == *key).unwrap();
            assert_eq!(row["restart_gate_local_tmux"], false, "{label}: {row}");
            assert_eq!(std::fs::read(direct_path).unwrap(), *bytes, "{label}");
            let response = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(response.path(), json!({"sessions": [row]}).to_string()).unwrap();
            let result = std::process::Command::new("/bin/bash")
                .arg(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/test_restart_foreign_active_turns_7770.sh"
                ))
                .arg("--api-response")
                .arg(response.path())
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{label}: shell must protect actual API row: {}{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            println!("{label}: {}", String::from_utf8_lossy(&result.stdout));
            for empty_name in ["", "  "] {
                let mut raw: Value = serde_json::from_slice(bytes).unwrap();
                raw["tmux_session_name"] = json!(empty_name);
                let empty_bytes = serde_json::to_vec(&raw).unwrap();
                std::fs::write(direct_path, &empty_bytes).unwrap();
                let opted: Value =
                    serde_json::from_slice(&get(&app, "/sessions?restart_gate=1").await).unwrap();
                let row = opted["sessions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["session_key"] == *key)
                    .unwrap();
                assert_eq!(row["restart_gate_local_tmux"], false, "{label}: empty name");
                assert_eq!(std::fs::read(direct_path).unwrap(), empty_bytes, "{label}");
            }
            std::fs::write(direct_path, bytes).unwrap();
        }
        assert_eq!(get(&app, "/sessions").await, default_before);
        for (label, key, _, channel) in keys {
            let row = rows.iter().find(|row| row["session_key"] == key).unwrap();
            assert_eq!(row["channel_id"], channel.to_string(), "{label}");
            assert_eq!(
                row["restart_gate_local_tmux"],
                label == "tmux",
                "{label}: {row}"
            );
        }
        assert_eq!(
            std::fs::read(path).unwrap(),
            before,
            "read-only projection must not backfill"
        );
        assert!(alive.load(std::sync::atomic::Ordering::Relaxed));
        assert!(
            tmux.take_calls().is_empty(),
            "host projection must not probe or change tmux"
        );
        db.drop().await;
    }
}
    };
}
#[cfg(all(test, unix))]
__adk_upper_server_routes_agents_crud_restart_gate_tests!();

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", macro_export)]
macro_rules! __adk_upper_server_routes_agents_crud_config_secret_tests {
    () => {
#[cfg(test)]
mod config_secret_tests {
    use crate::config::disk_write::test_support::*;

    #[test]
    fn duplicate_metadata_update_keeps_disk_secrets() {
        let root = tempfile::tempdir().unwrap();
        let _env = crate::config::test_env::set_agentdesk_root_for_test(root.path());
        let path = crate::runtime_layout::config_file_path(root.path());
        write_secret_config(&path, "agents:\n  - id: dup-agent\n    name: Dup\n");

        super::update_duplicate_config_metadata("dup-agent", Some("Renamed"), None, None, None)
            .unwrap();

        assert_secrets_on_disk(&path);
        let saved = crate::config::load_from_path(&path).unwrap();
        assert_eq!(saved.agents[0].name, "Renamed");
    }
}
    };
}
#[cfg(test)]
__adk_upper_server_routes_agents_crud_config_secret_tests!();

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", macro_export)]
macro_rules! __adk_upper_server_routes_agents_crud_prompt_auto_commit_tests {
    () => {
#[cfg(test)]
mod prompt_auto_commit_tests {
    use std::path::Path;

    fn git(repo: &Path, args: &[&str]) -> Vec<u8> {
        let output = super::GitCommand::new()
            .repo(repo)
            .args(args)
            .run_output()
            .unwrap();
        output.stdout
    }

    fn fixture(prompt: &str, tracked: bool) -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path();
        git(repo, &["init", "-q"]);
        git(repo, &["config", "user.name", "Prompt test"]);
        git(
            repo,
            &["config", "user.email", "prompt-test@example.invalid"],
        );
        git(repo, &["config", "commit.gpgsign", "false"]);
        git(repo, &["config", "core.hooksPath", ".git/no-hooks"]);
        std::fs::write(repo.join("unrelated.txt"), "base\n").unwrap();
        std::fs::write(repo.join("worktree.txt"), "base\n").unwrap();
        std::fs::write(repo.join("prompta.md"), "base\n").unwrap();
        if tracked {
            std::fs::write(repo.join(prompt), "old prompt\n").unwrap();
        }
        git(repo, &["add", "."]);
        git(repo, &["commit", "-qm", "Initial"]);
        std::fs::write(repo.join("unrelated.txt"), "staged\n").unwrap();
        std::fs::write(repo.join("prompta.md"), "staged\n").unwrap();
        git(repo, &["add", "unrelated.txt", "prompta.md"]);
        std::fs::write(repo.join("unrelated.txt"), "staged plus unstaged\n").unwrap();
        std::fs::write(repo.join("worktree.txt"), "unstaged\n").unwrap();
        std::fs::write(repo.join(prompt), "new prompt\n").unwrap();
        temp
    }

    fn unrelated_state(repo: &Path) -> Vec<Vec<u8>> {
        vec![
            git(
                repo,
                &[
                    "diff",
                    "--cached",
                    "--binary",
                    "--",
                    "unrelated.txt",
                    "worktree.txt",
                    "prompta.md",
                ],
            ),
            git(
                repo,
                &[
                    "diff",
                    "--binary",
                    "--",
                    "unrelated.txt",
                    "worktree.txt",
                    "prompta.md",
                ],
            ),
            git(
                repo,
                &[
                    "ls-files",
                    "--stage",
                    "--",
                    "unrelated.txt",
                    "worktree.txt",
                    "prompta.md",
                ],
            ),
            std::fs::read(repo.join("unrelated.txt")).unwrap(),
            std::fs::read(repo.join("worktree.txt")).unwrap(),
            std::fs::read(repo.join("prompta.md")).unwrap(),
        ]
    }

    #[tokio::test]
    async fn prompt_auto_commit_only_commits_requested_path_and_preserves_other_changes() {
        for (prompt, tracked) in [
            ("prompt.md", true),
            ("-prompt[ab].md", true),
            ("prompt[ab].md", true),
            ("new prompt.md", false),
        ] {
            let temp = fixture(prompt, tracked);
            let repo = temp.path();
            let before = unrelated_state(repo);
            let result = super::run_prompt_auto_commit(&repo.join(prompt), Some("Prompt only"))
                .await
                .unwrap();
            assert_eq!(result["message"], "Prompt only");
            assert_eq!(
                git(
                    repo,
                    &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"]
                ),
                format!("{prompt}\n").into_bytes()
            );
            assert_eq!(
                git(repo, &["show", &format!("HEAD:{prompt}")]),
                b"new prompt\n"
            );
            assert_eq!(unrelated_state(repo), before);
        }
    }

    #[tokio::test]
    async fn prompt_auto_commit_failure_preserves_unrelated_index_and_worktree() {
        let temp = fixture("prompt.md", true);
        let repo = temp.path();
        let before = unrelated_state(repo);
        let head = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["config", "commit.gpgsign", "true"]);
        git(repo, &["config", "gpg.format", "openpgp"]);
        git(
            repo,
            &[
                "config",
                "gpg.program",
                repo.join("missing-signing-program").to_str().unwrap(),
            ],
        );
        let response = super::write_prompt_at_path_if_changed(
            &repo.join("prompt.md"),
            "api prompt\n",
            true,
            None,
        )
        .await
        .expect("a commit failure is reported in the response, not as an error");
        assert_eq!(response["changed"], true);
        let error = response["auto_commit"]["error"].as_str().unwrap();
        assert!(error.starts_with("git commit prompt failed:"), "{error}");
        assert_eq!(git(repo, &["rev-parse", "HEAD"]), head);
        assert_eq!(unrelated_state(repo), before);
        assert_eq!(
            std::fs::read(repo.join("prompt.md")).unwrap(),
            b"api prompt\n"
        );
    }
}
    };
}
#[cfg(test)]
__adk_upper_server_routes_agents_crud_prompt_auto_commit_tests!();
