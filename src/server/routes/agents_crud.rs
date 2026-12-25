//! Agent CRUD handlers + system listing endpoints.
//! Extracted from mod.rs for #102.

pub(super) mod dashboard_response;
use dashboard_response::{AgentListItem, AgentListResponse, SessionListItem, SessionListResponse};

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use sqlx::postgres::PgRow;

use super::respond::{POOL_UNAVAILABLE, require_db_pool};
use super::{AppState, agents_setup};
use crate::db::agent_read::{AgentChannelColumns, AgentColumnValue, NewAgentRow};
use crate::db::session_status::presence_status;
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::agent_prompt::{resolve_agent_prompt_path, write_prompt_if_changed};
use crate::services::agents::query::agent_exists_pg;
use crate::services::cluster::{node_registry, session_routing};
use crate::services::discord::health::turn_busy;
use crate::services::discord::org_schema::api_agent_identity;
use crate::services::observability::session_inventory::derive_visual_status;
use crate::services::onboarding::secretary;
use crate::utils::input_validation::validate_agent_id;

// ── Query / Body structs ─────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub(super) struct CreateAgentBody {
    id: String,
    name: String,
    name_ko: Option<String>,
    provider: Option<String>,
    avatar_emoji: Option<String>,
    discord_channel_id: Option<String>,
    discord_channel_alt: Option<String>,
    discord_channel_cc: Option<String>,
    discord_channel_cdx: Option<String>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
pub(super) struct UpdateAgentBody {
    name: Option<String>,
    name_ko: Option<String>,
    provider: Option<String>,
    avatar_emoji: Option<String>,
    discord_channel_id: Option<String>,
    discord_channel_alt: Option<String>,
    discord_channel_cc: Option<String>,
    discord_channel_cdx: Option<String>,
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
    #[serde(
        default,
        deserialize_with = "super::provider_auth_profiles::deserialize_auth_profile_patch"
    )]
    auth_profile: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
pub(super) struct DuplicateAgentBody {
    #[serde(alias = "newRoleId", alias = "new_agent_id")]
    new_agent_id: String,
    name: Option<String>,
    name_ko: Option<String>,
    avatar_emoji: Option<String>,
    provider: Option<String>,
    #[serde(alias = "channelId")]
    channel_id: Option<String>,
    #[serde(default)]
    skills: Vec<String>,
    #[serde(default)]
    dry_run: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, serde::Serialize)]
struct AgentManagementFields {
    prompt_path: Option<String>,
    prompt_content: Option<String>,
    secretary_answers: Option<Vec<String>>,
}

fn clean_optional_text(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn database_error(error: impl ToString) -> AppError {
    AppError::database(error.to_string())
}

fn config_error(error: impl Into<String>) -> AppError {
    AppError::internal(error).with_code(ErrorCode::Config)
}

fn agent_not_found() -> AppError {
    AppError::not_found("agent not found")
}

async fn load_agent_pg(pool: &sqlx::PgPool, id: &str) -> AppResult<Option<ManagedAgent>> {
    let row = crate::db::agent_read::load_agent_row(pool, id)
        .await
        .map_err(AppError::database)?;
    Ok(row.map(|row| {
        let item = agent_row(&row, Some(id));
        let path = resolve_agent_prompt_path(id, item.provider.as_deref());
        let prompt_content = (path.as_ref()).and_then(|path| std::fs::read_to_string(path).ok());
        let fields = AgentManagementFields {
            secretary_answers: secretary::read(prompt_content.as_deref().unwrap_or_default())
                .map(|(_, answers)| answers.to_vec()),
            prompt_content,
            prompt_path: path.map(|path| path.display().to_string()),
        };
        ManagedAgent { item, fields }
    }))
}

fn agent_row(row: &PgRow, request_id: Option<&str>) -> AgentListItem {
    let text = |key: &str| row.try_get::<Option<String>, _>(key).ok().flatten();
    let number = |key: &str| row.try_get::<Option<i64>, _>(key).ok().flatten();
    let role_id = text("id");
    let id = role_id.as_deref().unwrap_or_default();
    let decoded_name = text("name");
    let name = decoded_name.as_deref().unwrap_or_default();
    let (identity_id, identity_name) = match request_id {
        Some(request_id) => (request_id, decoded_name.as_deref()),
        None => (id, Some(name)),
    };
    let provider = text("provider");
    let status = text("status");
    let visual = derive_visual_status(
        text("current_session_status")
            .as_deref()
            .or(status.as_deref()),
        turn_busy(text("runtime_channel_id").as_deref()),
        row.try_get("current_active_children").unwrap_or(0),
    );
    let discord_channel_cdx = text("discord_channel_cdx");
    AgentListItem {
        id: id.to_owned(),
        name: name.to_owned(),
        name_ko: text("name_ko"),
        identity: api_agent_identity(identity_id, provider.as_deref(), identity_name).into(),
        cli_provider: provider.clone(),
        provider,
        avatar_emoji: text("avatar_emoji"),
        discord_channel_id: text("discord_channel_id"),
        discord_channel_alt: text("discord_channel_alt"),
        discord_channel_cc: text("discord_channel_cc"),
        discord_channel_id_codex: discord_channel_cdx.clone(),
        discord_channel_cdx,
        status,
        visual_status: visual.display(),
        visual_status_emoji: visual.emoji().into(),
        visual_status_code: visual.code().into(),
        stats_tasks_done: number("tasks_done").unwrap_or(0),
        stats_tokens: number("total_tokens").unwrap_or(0),
        sprite_number: number("sprite_number"),
        created_at: text("created_at"),
        role_id,
        personality: (),
        current_task_id: text("current_task"),
        current_thread_channel_id: text("current_thread_channel_id"),
    }
}

// ── Handlers ─────────────────────────────────────────────────────

pub(super) async fn list_agents(
    State(state): State<AppState>,
) -> AppResult<(StatusCode, Json<AgentListResponse>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;
    let rows = crate::db::agent_read::list_agent_rows(pool)
        .await
        .map_err(AppError::database)?;
    let agents = rows.iter().map(|row| agent_row(row, None)).collect();
    Ok((StatusCode::OK, Json(AgentListResponse { agents })))
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
struct ManagedAgent {
    #[serde(flatten)]
    item: AgentListItem,
    #[serde(flatten)]
    fields: AgentManagementFields,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub(super) struct AgentResponse {
    agent: ManagedAgent,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub(super) struct AgentUpdateResponse {
    agent: ManagedAgent,
    prompt: Option<Value>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub(super) struct AgentDeleteResponse {
    ok: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub(super) struct AgentDuplicateResponse {
    ok: bool,
    duplicate: bool,
    source_agent_id: String,
    new_agent_id: String,
    setup: agents_setup::AgentSetupResponse,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    agent: Option<ManagedAgent>,
}

pub(super) async fn get_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<(StatusCode, Json<AgentResponse>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;
    let agent = load_agent_pg(pool, &id)
        .await?
        .ok_or_else(agent_not_found)?;
    Ok((StatusCode::OK, Json(AgentResponse { agent })))
}

pub(super) async fn create_agent(
    State(state): State<AppState>,
    Json(body): Json<CreateAgentBody>,
) -> AppResult<(StatusCode, Json<AgentResponse>)> {
    let id = body.id.trim();
    validate_agent_id(id).map_err(AppError::bad_request)?;
    let pool = require_db_pool(state.pg_pool_ref())?;
    let row = NewAgentRow {
        id,
        name: &body.name,
        name_ko: body.name_ko.as_deref(),
        provider: body.provider.as_deref(),
        avatar_emoji: body.avatar_emoji.as_deref(),
        channels: AgentChannelColumns::mirrored(
            body.discord_channel_id,
            body.discord_channel_alt,
            body.discord_channel_cc,
            body.discord_channel_cdx,
        ),
    };
    crate::db::agent_read::insert_agent_row(pool, &row)
        .await
        .map_err(|error| {
            if crate::db::agent_read::is_duplicate_agent(&error) {
                AppError::conflict("agent already_exists; use PATCH to update")
                    .with_context("reason", "already_exists")
                    .with_context("id", id)
            } else {
                database_error(error)
            }
        })?;

    let agent = load_agent_pg(pool, id)
        .await?
        .ok_or_else(|| AppError::database("agent insert succeeded but readback failed"))?;
    crate::eventbus::emit_event(
        &state.broadcast_tx,
        "agent_created",
        json!({ "id": id, "agent": agent }),
    );
    Ok((StatusCode::CREATED, Json(AgentResponse { agent })))
}

pub(super) async fn update_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<UpdateAgentBody>,
) -> AppResult<(StatusCode, Json<AgentUpdateResponse>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;
    let provider = body.provider.or(body.cli_provider);
    let text = |column: &'static str, value: Option<String>| {
        value.map(|value| (column, AgentColumnValue::Text(Some(value))))
    };
    let mut columns: Vec<_> = [
        text("name", body.name),
        text("name_ko", body.name_ko),
        text("provider", provider.clone()),
        text("avatar_emoji", body.avatar_emoji),
        body.sprite_number
            .map(|value| ("sprite_number", AgentColumnValue::Integer(value))),
        text("status", body.status),
        text("description", body.description),
        text("system_prompt", body.system_prompt.or(body.personality)),
    ]
    .into_iter()
    .flatten()
    .collect();
    let channel_patch = [
        &body.discord_channel_id,
        &body.discord_channel_alt,
        &body.discord_channel_cc,
        &body.discord_channel_cdx,
    ];
    if channel_patch.iter().any(|value| value.is_some()) {
        let existing = crate::db::agents::load_agent_channel_bindings_pg(pool, &id)
            .await
            .map_err(database_error)?
            .ok_or_else(agent_not_found)?;
        let channels = AgentChannelColumns::mirrored(
            body.discord_channel_id.or(existing.discord_channel_id),
            body.discord_channel_alt.or(existing.discord_channel_alt),
            body.discord_channel_cc.or(existing.discord_channel_cc),
            body.discord_channel_cdx.or(existing.discord_channel_cdx),
        );
        columns.extend([
            ("discord_channel_id", AgentColumnValue::Text(channels.id)),
            ("discord_channel_alt", AgentColumnValue::Text(channels.alt)),
            ("discord_channel_cc", AgentColumnValue::Text(channels.cc)),
            ("discord_channel_cdx", AgentColumnValue::Text(channels.cdx)),
        ]);
    }
    let mut prompt = None;
    if let Some(content) = &body.prompt_content {
        if !agent_exists_pg(pool, &id).await.map_err(database_error)? {
            return Err(agent_not_found());
        }
        let commit_message = body.commit_message.as_deref();
        prompt = Some(
            write_prompt_if_changed(
                &id,
                provider.as_deref(),
                content,
                body.auto_commit,
                commit_message,
            )
            .await
            .map_err(config_error)?,
        );
    }

    if columns.is_empty() && prompt.is_none() && body.auth_profile.is_none() {
        return Err(AppError::bad_request("no fields to update"));
    }
    if !columns.is_empty()
        && !crate::db::agent_read::update_agent_columns(pool, &id, columns)
            .await
            .map_err(database_error)?
    {
        return Err(agent_not_found());
    }
    if let Some(auth_profile) = &body.auth_profile {
        super::provider_auth_profiles::apply_agent_auth_profile_patch(&id, auth_profile)?;
    }

    let agent = load_agent_pg(pool, &id)
        .await?
        .ok_or_else(|| AppError::database("agent update succeeded but readback failed"))?;
    Ok((StatusCode::OK, Json(AgentUpdateResponse { agent, prompt })))
}

fn update_duplicate_config_metadata(
    new_agent_id: &str,
    name: &str,
    name_ko: Option<&str>,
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
    agent.name = name.to_string();
    agent.name_ko = name_ko.map(str::to_string);
    agent.avatar_emoji = avatar_emoji.map(str::to_string);
    crate::config::save_to_path(&path, &config)
        .map_err(|error| format!("write config '{}': {error}", path.display()))
}

pub(super) async fn duplicate_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<DuplicateAgentBody>,
) -> AppResult<(StatusCode, Json<AgentDuplicateResponse>)> {
    let new_agent_id = body.new_agent_id.trim().to_string();
    validate_agent_id(&new_agent_id).map_err(AppError::bad_request)?;
    let channel_id = clean_optional_text(body.channel_id)
        .ok_or_else(|| AppError::bad_request("channel_id is required"))?;

    let pool = require_db_pool(state.pg_pool_ref())?;
    let source = load_agent_pg(pool, &id)
        .await?
        .ok_or_else(agent_not_found)?;

    let provider = clean_optional_text(body.provider)
        .or(source.item.provider)
        .unwrap_or_else(|| "claude".to_string());
    let prompt_template_path = source
        .fields
        .prompt_path
        .or_else(|| {
            resolve_agent_prompt_path(&id, Some(&provider)).map(|path| path.display().to_string())
        })
        .ok_or_else(|| config_error("source prompt path could not be resolved"))?;

    let setup_body = agents_setup::AgentSetupBody {
        agent_id: new_agent_id.clone(),
        channel_id,
        provider,
        prompt_template_path,
        skills: body.skills,
        dry_run: body.dry_run,
    };
    let (setup_status, Json(setup)) =
        agents_setup::setup_agent(State(state.clone()), Json(setup_body)).await;
    let mut response = AgentDuplicateResponse {
        ok: setup_status.is_success(),
        duplicate: true,
        source_agent_id: id,
        new_agent_id,
        setup,
        agent: None,
    };
    if body.dry_run || !response.ok {
        return Ok((setup_status, Json(response)));
    }

    let new_agent_id = &response.new_agent_id;
    let name = clean_optional_text(body.name).unwrap_or(source.item.name);
    let name_ko = clean_optional_text(body.name_ko).or(source.item.name_ko);
    let avatar_emoji = clean_optional_text(body.avatar_emoji).or(source.item.avatar_emoji);
    let (name_ko, avatar_emoji) = (name_ko.as_deref(), avatar_emoji.as_deref());
    crate::db::agent_read::update_duplicate_agent_metadata(
        pool,
        new_agent_id,
        &name,
        name_ko,
        avatar_emoji,
    )
    .await
    .map_err(AppError::database)?;
    update_duplicate_config_metadata(new_agent_id, &name, name_ko, avatar_emoji)
        .map_err(config_error)?;

    response.agent = load_agent_pg(pool, new_agent_id).await.ok().flatten();
    Ok((StatusCode::CREATED, Json(response)))
}

pub(super) async fn delete_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<(StatusCode, Json<AgentDeleteResponse>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;
    if !crate::db::agent_read::delete_agent_row(pool, &id)
        .await
        .map_err(database_error)?
    {
        return Err(agent_not_found());
    }
    crate::eventbus::emit_event(&state.broadcast_tx, "agent_deleted", json!({ "id": id }));
    Ok((StatusCode::OK, Json(AgentDeleteResponse { ok: true })))
}

pub(super) async fn list_sessions(
    State(state): State<AppState>,
) -> AppResult<(StatusCode, Json<SessionListResponse>)> {
    let refused = |message: String| AppError::new(StatusCode::OK, ErrorCode::Database, message);
    let pool = state
        .pg_pool_ref()
        .ok_or_else(|| refused(POOL_UNAVAILABLE.into()))?;
    let rows = crate::db::agent_read::list_open_session_rows(pool)
        .await
        .map_err(|error| refused(format!("query failed: {error}")))?;
    let lease_ttl_secs = state.config.cluster.lease_ttl_secs.max(1);
    let worker_nodes = node_registry::list_worker_nodes(pool, lease_ttl_secs)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!("failed to list worker nodes for session owner routing: {error}");
            Vec::new()
        });
    let local_instance_id = state.cluster_instance_id.as_deref();
    let sessions = rows
        .iter()
        .map(|row| {
            let text = |key: &str| row.try_get::<Option<String>, _>(key).ok().flatten();
            let instance_id = text("instance_id");
            let owner = session_routing::session_owner_routing_status(
                instance_id.as_deref(),
                local_instance_id,
                &worker_nodes,
            );
            let status = text("status");
            let busy = turn_busy(text("runtime_channel_id").as_deref());
            SessionListItem {
                id: row.try_get::<i64, _>("id").unwrap_or(0),
                session_key: text("session_key"),
                instance_id,
                agent_id: text("agent_id"),
                channel_id: text("channel_id"),
                provider: text("provider"),
                status: presence_status(status.as_deref(), busy)
                    .map(Into::into)
                    .or(status),
                model: text("model"),
                tokens: row.try_get::<i64, _>("tokens").unwrap_or(0),
                cwd: text("cwd"),
                last_heartbeat: text("last_heartbeat"),
                owner,
            }
        })
        .collect();
    Ok((StatusCode::OK, Json(SessionListResponse { sessions })))
}

#[cfg(test)]
mod config_secret_tests {
    use crate::config::disk_write::test_support::*;

    #[test]
    fn duplicate_metadata_update_keeps_disk_secrets() {
        let root = tempfile::tempdir().unwrap();
        let _env = crate::config::test_env::set_agentdesk_root_for_test(root.path());
        let path = crate::runtime_layout::config_file_path(root.path());
        write_secret_config(&path, "agents:\n  - id: dup-agent\n    name: Dup\n");

        super::update_duplicate_config_metadata("dup-agent", "Renamed", None, None).unwrap();

        assert_secrets_on_disk(&path);
        let saved = crate::config::load_from_path(&path).unwrap();
        assert_eq!(saved.agents[0].name, "Renamed");
    }
}
