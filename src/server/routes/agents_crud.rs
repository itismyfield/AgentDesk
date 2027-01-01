pub(super) mod dashboard_response;
use dashboard_response::{AgentListItem, AgentListResponse, SessionListItem, SessionListResponse};

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use sqlx::postgres::PgRow;

use super::respond::{POOL_UNAVAILABLE, require_db_pool};
use super::{AppState, agents_setup};
use crate::config::{Config, runtime_config_optional};
use crate::db::agents::{self, AgentPatch};
use crate::db::session_status::presence_status;
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::agent_prompt::{resolve_agent_prompt_path, write_prompt_if_changed};
use crate::services::chat::agentdesk_config::{AgentDefinitionEdit, AgentDisplay};
use crate::services::chat::org_schema::api_agent_identity;
use crate::services::chat::status::turn_busy;
use crate::services::cluster::{node_registry, session_routing};
use crate::services::observability::session_inventory::derive_visual_status;
use crate::services::onboarding::secretary;
use crate::utils::input_validation::validate_agent_id;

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
        let item = agent_row(&row, Some(id), runtime_config_optional().as_ref());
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

fn agent_row(row: &PgRow, request_id: Option<&str>, config: Option<&Config>) -> AgentListItem {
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
    let peer_keywords = crate::db::agent_read::directory_entry(row, config)
        .map(|(_, keywords)| keywords.to_vec())
        .or_else(|| {
            let agent = config?
                .agents
                .iter()
                .find(|a| a.id == id && a.peer_directory)?;
            let aliases: Vec<_> = agent
                .peer_keywords
                .iter()
                .filter(|k| k.starts_with("호칭:"))
                .cloned()
                .collect();
            (!aliases.is_empty()).then_some(aliases)
        });
    AgentListItem {
        id: id.to_owned(),
        name: name.to_owned(),
        name_ko: text("name_ko"),
        identity: api_agent_identity(identity_id, provider.as_deref(), identity_name).into(),
        cli_provider: text("cli_provider"),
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
        peer_keywords,
        last_talk: None,
    }
}

#[derive(Default, Deserialize)]
pub(super) struct AgentListQuery {
    last_talk: Option<String>,
}

async fn attach_last_talk(
    pool: &sqlx::PgPool,
    agents: &mut [AgentListItem],
) -> Result<(), sqlx::Error> {
    let ids: Vec<_> = agents.iter().map(|agent| agent.id.as_str()).collect();
    let mut talks = std::collections::HashMap::new();
    for row in crate::db::agent_read::last_talk_rows(pool, &ids).await? {
        let created_at: chrono::DateTime<chrono::Utc> = row.try_get("created_at")?;
        talks.insert(
            row.try_get::<String, _>("owner")?,
            dashboard_response::LastTalk {
                role: row.try_get("role")?,
                text: row.try_get("preview")?,
                channel_id: row.try_get("channel_id")?,
                created_at: created_at.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
            },
        );
    }
    for agent in agents {
        agent.last_talk = Some(talks.remove(&agent.id));
    }
    Ok(())
}

pub(super) async fn list_agents(
    State(state): State<AppState>,
    Query(query): Query<AgentListQuery>,
) -> AppResult<(StatusCode, Json<AgentListResponse>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;
    let rows = crate::db::agent_read::list_agent_rows(pool)
        .await
        .map_err(AppError::database)?;
    let config = runtime_config_optional();
    let mut agents: Vec<_> = rows
        .iter()
        .map(|row| agent_row(row, None, config.as_ref()))
        .collect();
    if query.last_talk.as_deref() == Some("1") {
        attach_last_talk(pool, &mut agents)
            .await
            .map_err(|e| AppError::database(format!("last talk: {e}")))?;
    }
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

fn agent_taken(id: &str) -> AppError {
    AppError::conflict("agent already_exists; use PATCH to update")
        .with_context("reason", "already_exists")
        .with_context("id", id)
}

async fn save_definition(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    mut edit: AgentDefinitionEdit,
    write: agents::DefinitionWrite<'_>,
) -> AppResult<()> {
    if !crate::services::settings::startup::upsert_agent_from_config_pg(
        &mut tx,
        edit.agent(),
        write,
    )
    .await
    .map_err(AppError::database)?
    {
        return Err(agent_taken(&edit.agent().id));
    }
    edit.save().map_err(config_error)?;
    tx.commit().await.map_err(database_error)
}

pub(super) async fn create_agent(
    State(state): State<AppState>,
    Json(body): Json<CreateAgentBody>,
) -> AppResult<(StatusCode, Json<AgentResponse>)> {
    let id = body.id.trim();
    validate_agent_id(id).map_err(AppError::bad_request)?;
    let pool = require_db_pool(state.pg_pool_ref())?;
    let tx = agents::begin_definition_edit_pg(pool)
        .await
        .map_err(database_error)?;
    let mut edit = AgentDefinitionEdit::created(id)
        .map_err(config_error)?
        .ok_or_else(|| agent_taken(id))?;
    let channels = [
        body.discord_channel_id.as_deref(),
        body.discord_channel_alt.as_deref(),
        body.discord_channel_cc.as_deref(),
        body.discord_channel_cdx.as_deref(),
    ];
    let names_ai = channels[1..]
        .iter()
        .flatten()
        .any(|channel| !channel.trim().is_empty());
    let unnamed = body.provider.is_none() && !names_ai;
    let fallback = unnamed
        .then(crate::config_live_reload::default_channel_provider)
        .flatten();
    let provider = body
        .provider
        .as_deref()
        .or(fallback.as_ref().map(|provider| provider.as_str()));
    edit.rebind(provider, channels)
        .map_err(AppError::bad_request)?;
    let agent = edit.agent();
    if body.provider.is_none() {
        let mut bound = agent
            .channels
            .iter()
            .filter(|(_, channel)| channel.target().is_some());
        if let Some((provider, _)) = bound.next()
            && bound.next().is_none()
        {
            agent.provider = provider.to_string();
        }
    }
    agent.name = body.name;
    agent.name_ko = body.name_ko;
    agent.avatar_emoji = body.avatar_emoji;
    save_definition(tx, edit, agents::DefinitionWrite::Create).await?;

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
    let channels = [
        body.discord_channel_id,
        body.discord_channel_alt,
        body.discord_channel_cc,
        body.discord_channel_cdx,
    ];
    let patch = AgentPatch {
        sprite_number: body.sprite_number,
        status: body.status,
        description: body.description,
        system_prompt: body.system_prompt.or(body.personality),
    };
    let defines = body.name.is_some()
        || body.name_ko.is_some()
        || body.avatar_emoji.is_some()
        || provider.is_some()
        || channels.iter().any(Option::is_some);
    if !defines
        && patch == AgentPatch::default()
        && body.prompt_content.is_none()
        && body.auth_profile.is_none()
    {
        return Err(AppError::bad_request("no fields to update"));
    }
    let mut tx = agents::begin_definition_edit_pg(pool)
        .await
        .map_err(database_error)?;
    if !agents::patch_agent_pg(&mut tx, &id, &patch)
        .await
        .map_err(database_error)?
    {
        return Err(agent_not_found());
    }
    if defines {
        let mut edit = AgentDefinitionEdit::existing(&id)
            .map_err(config_error)?
            .ok_or_else(|| AppError::not_found("agent is not defined in agentdesk.yaml"))?;
        edit.rebind(
            provider.as_deref(),
            channels.each_ref().map(Option::as_deref),
        )
        .map_err(AppError::bad_request)?;
        let agent = edit.agent();
        agent.name = body.name.unwrap_or_else(|| std::mem::take(&mut agent.name));
        agent.name_ko = body.name_ko.or_else(|| agent.name_ko.take());
        agent.avatar_emoji = body.avatar_emoji.or_else(|| agent.avatar_emoji.take());
        let write = if provider.is_some() {
            agents::DefinitionWrite::SetProvider
        } else {
            agents::DefinitionWrite::Refresh
        };
        save_definition(tx, edit, write).await?;
        if provider.is_some()
            && let Some(registry) = &state.health_registry
            && let Ok(Some(binding)) = agents::load_agent_channel_bindings_pg(pool, &id).await
            && let Some(previous) = &binding.previous
            && let Some(channel) = binding.switchable_channel().and_then(|id| id.parse().ok())
            && let Some(source) = registry
                .shared_for_provider_on_channel(previous, channel)
                .await
        {
            let _ = source.transfer_waiting(channel).await;
        }
    } else {
        tx.commit().await.map_err(database_error)?;
    }
    if let Some(auth_profile) = &body.auth_profile {
        super::provider_auth_profiles::apply_agent_auth_profile_patch(&id, auth_profile)?;
    }
    let mut prompt = None;
    if let Some(content) = &body.prompt_content {
        let commit_message = body.commit_message.as_deref();
        let written = write_prompt_if_changed(&id, content, body.auto_commit, commit_message);
        prompt = Some(written.await.map_err(config_error)?);
    }

    let agent = load_agent_pg(pool, &id)
        .await?
        .ok_or_else(|| AppError::database("agent update succeeded but readback failed"))?;
    Ok((StatusCode::OK, Json(AgentUpdateResponse { agent, prompt })))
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

    let display = AgentDisplay {
        name: clean_optional_text(body.name).unwrap_or(source.item.name),
        name_ko: clean_optional_text(body.name_ko).or(source.item.name_ko),
        avatar_emoji: clean_optional_text(body.avatar_emoji).or(source.item.avatar_emoji),
    };
    let provider = match clean_optional_text(body.provider) {
        Some(provider) => provider,
        None => agents::load_agent_channel_bindings_pg(pool, &id)
            .await
            .map_err(database_error)?
            .and_then(|bindings| bindings.sole_mapped_provider_kind())
            .map(|provider| provider.as_str().to_owned())
            .or(source.item.provider)
            .or_else(|| {
                crate::config_live_reload::default_channel_provider()
                    .map(|provider| provider.as_str().to_owned())
            })
            .ok_or_else(|| config_error("default AI unavailable"))?,
    };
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
        display: Some(display),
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

    response.agent = load_agent_pg(pool, &response.new_agent_id)
        .await
        .ok()
        .flatten();
    Ok((StatusCode::CREATED, Json(response)))
}

pub(super) async fn delete_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<(StatusCode, Json<AgentDeleteResponse>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;
    let mut tx = agents::begin_definition_edit_pg(pool)
        .await
        .map_err(database_error)?;
    let edit = AgentDefinitionEdit::existing(&id).map_err(config_error)?;
    let deleted = agents::delete_agent_row_pg(&mut tx, &id)
        .await
        .map_err(database_error)?;
    if !deleted && edit.is_none() {
        return Err(agent_not_found());
    }
    if let Some(edit) = edit {
        edit.remove().map_err(config_error)?;
    }
    tx.commit().await.map_err(database_error)?;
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
