//! Agent CRUD handlers + system listing endpoints.
//! Extracted from mod.rs for #102.

pub(super) mod dashboard_response;
use dashboard_response::{
    AgentListItem, AgentListResponse, SessionListItem, SessionListResponse, SessionRestartGate,
};

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use sqlx::postgres::PgRow;

use super::respond::require_db_pool;
use super::{AppState, agents_setup};
use crate::db::agent_read::{AgentChannelColumns, AgentColumnValue, NewAgentRow};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::agent_prompt::{resolve_agent_prompt_path, write_prompt_if_changed};
use crate::services::agents::query::agent_exists_pg;
use crate::services::cluster::{node_registry, session_routing};
use crate::services::discord::org_schema::api_agent_identity;
use crate::services::observability::session_inventory::derive_visual_status;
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
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    name_ko: Option<String>,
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

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, serde::Serialize)]
struct AgentManagementFields {
    prompt_path: Option<String>,
    prompt_content: Option<String>,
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

async fn list_agents_pg(pool: &sqlx::PgPool) -> Result<Vec<AgentListItem>, String> {
    let rows = crate::db::agent_read::list_agent_rows(pool).await?;
    Ok(rows.iter().map(|row| agent_row(row, None)).collect())
}

async fn load_agent_pg(pool: &sqlx::PgPool, id: &str) -> Result<Option<ManagedAgent>, String> {
    let row = crate::db::agent_read::load_agent_row(pool, id).await?;
    Ok(row.as_ref().map(|row| {
        let item = agent_row(row, Some(id));
        let fields = load_agent_management_fields(id, item.provider.as_deref());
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
    let (visual_status, visual_status_emoji, visual_status_code) =
        visual_status_fields(row, status.as_deref());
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
        visual_status,
        visual_status_emoji,
        visual_status_code,
        stats_tasks_done: number("tasks_done").unwrap_or(0),
        stats_tokens: number("total_tokens").unwrap_or(0),
        sprite_number: number("sprite_number"),
        created_at: text("created_at"),
        alias: (),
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
    let agents = list_agents_pg(pool).await.map_err(AppError::database)?;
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
        .await
        .map_err(AppError::database)?
        .ok_or_else(|| AppError::not_found("agent not found"))?;
    Ok((StatusCode::OK, Json(AgentResponse { agent })))
}

pub(super) async fn create_agent(
    State(state): State<AppState>,
    Json(body): Json<CreateAgentBody>,
) -> AppResult<(StatusCode, Json<AgentResponse>)> {
    let mut body = body;
    body.id = body.id.trim().to_string();
    validate_agent_id(&body.id).map_err(AppError::bad_request)?;
    let pool = require_db_pool(state.pg_pool_ref())?;
    let row = NewAgentRow {
        id: &body.id,
        name: &body.name,
        name_ko: body.name_ko.as_deref(),
        provider: body.provider.as_deref(),
        avatar_emoji: body.avatar_emoji.as_deref(),
        channels: AgentChannelColumns::mirrored(
            body.discord_channel_id.clone(),
            body.discord_channel_alt.clone(),
            body.discord_channel_cc.clone(),
            body.discord_channel_cdx.clone(),
        ),
    };
    match crate::db::agent_read::insert_agent_row(pool, &row).await {
        Err(error) if crate::db::agent_read::is_duplicate_agent(&error) => {
            return Err(
                AppError::conflict("agent already_exists; use PATCH to update")
                    .with_context("reason", "already_exists")
                    .with_context("id", &body.id),
            );
        }
        inserted => inserted.map_err(|error| AppError::database(error.to_string()))?,
    }

    match load_agent_pg(pool, &body.id).await {
        Ok(Some(agent)) => {
            crate::eventbus::emit_event(
                &state.broadcast_tx,
                "agent_created",
                json!({ "id": body.id, "agent": agent }),
            );
            Ok((StatusCode::CREATED, Json(AgentResponse { agent })))
        }
        Ok(None) => Err(AppError::database(
            "agent insert succeeded but readback failed",
        )),
        Err(error) => Err(AppError::database(error)),
    }
}

pub(super) async fn update_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<UpdateAgentBody>,
) -> AppResult<(StatusCode, Json<AgentUpdateResponse>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;
    let text = |column: &'static str, value: Option<&String>| {
        value.map(|value| (column, AgentColumnValue::Text(Some(value.clone()))))
    };
    let mut columns: Vec<_> = [
        text("name", body.name.as_ref()),
        text("name_ko", body.name_ko.as_ref()),
        text(
            "provider",
            body.provider.as_ref().or(body.cli_provider.as_ref()),
        ),
        text("avatar_emoji", body.avatar_emoji.as_ref()),
        body.sprite_number
            .map(|value| ("sprite_number", AgentColumnValue::Integer(value))),
        text("status", body.status.as_ref()),
        text("description", body.description.as_ref()),
        text(
            "system_prompt",
            body.system_prompt.as_ref().or(body.personality.as_ref()),
        ),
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
        let existing = match crate::db::agents::load_agent_channel_bindings_pg(pool, &id).await {
            Ok(Some(existing)) => existing,
            Ok(None) => return Err(AppError::not_found("agent not found")),
            Err(error) => {
                return Err(AppError::database(format!("{error}")));
            }
        };
        let channels = AgentChannelColumns::mirrored(
            body.discord_channel_id
                .clone()
                .or(existing.discord_channel_id),
            body.discord_channel_alt
                .clone()
                .or(existing.discord_channel_alt),
            body.discord_channel_cc
                .clone()
                .or(existing.discord_channel_cc),
            body.discord_channel_cdx
                .clone()
                .or(existing.discord_channel_cdx),
        );
        columns.extend([
            ("discord_channel_id", AgentColumnValue::Text(channels.id)),
            ("discord_channel_alt", AgentColumnValue::Text(channels.alt)),
            ("discord_channel_cc", AgentColumnValue::Text(channels.cc)),
            ("discord_channel_cdx", AgentColumnValue::Text(channels.cdx)),
        ]);
    }
    let prompt_result = if let Some(ref prompt_content) = body.prompt_content {
        let exists = agent_exists_pg(pool, &id)
            .await
            .map_err(|error| format!("{error}"));
        match exists {
            Ok(false) => return Err(AppError::not_found("agent not found")),
            Ok(true) => match write_prompt_if_changed(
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
                return Err(AppError::database(error));
            }
        }
    } else {
        None
    };

    let updated_any = !columns.is_empty();
    if !updated_any && prompt_result.is_none() && body.auth_profile.is_none() {
        return Err(AppError::bad_request("no fields to update"));
    }

    if updated_any {
        match crate::db::agent_read::update_agent_columns(pool, &id, columns).await {
            Ok(false) => {
                return Err(AppError::not_found("agent not found"));
            }
            Ok(true) => {}
            Err(error) => {
                return Err(AppError::database(format!("{error}")));
            }
        }
    }

    if let Some(ref auth_profile) = body.auth_profile {
        super::provider_auth_profiles::apply_agent_auth_profile_patch(&id, auth_profile)?;
    }

    match load_agent_pg(pool, &id).await {
        Ok(Some(agent)) => Ok((
            StatusCode::OK,
            Json(AgentUpdateResponse {
                agent,
                prompt: prompt_result,
            }),
        )),
        Ok(None) => Err(AppError::database(
            "agent update succeeded but readback failed",
        )),
        Err(error) => Err(AppError::database(error)),
    }
}

fn update_duplicate_config_metadata(
    new_agent_id: &str,
    name: Option<&str>,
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
    if let Some(name) = name {
        agent.name = name.to_string();
    }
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
    let Some(channel_id) = clean_optional_text(body.channel_id.clone()) else {
        return Err(AppError::bad_request("channel_id is required"));
    };

    let pool = require_db_pool(state.pg_pool_ref())?;
    let source = match load_agent_pg(pool, &id).await {
        Ok(Some(agent)) => agent,
        Ok(None) => return Err(AppError::not_found("agent not found")),
        Err(error) => return Err(AppError::database(error)),
    };

    let provider = clean_optional_text(body.provider.clone())
        .or(source.item.provider)
        .unwrap_or_else(|| "claude".to_string());
    let prompt_path = source.fields.prompt_path.or_else(|| {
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
    let (setup_status, Json(setup)) =
        agents_setup::setup_agent(State(state.clone()), Json(setup_body)).await;
    if body.dry_run || !setup_status.is_success() {
        return Ok((
            setup_status,
            Json(AgentDuplicateResponse {
                ok: setup_status.is_success(),
                duplicate: true,
                source_agent_id: id,
                new_agent_id,
                setup,
                agent: None,
            }),
        ));
    }

    let name = clean_optional_text(body.name.clone()).unwrap_or(source.item.name);
    let name_ko = clean_optional_text(body.name_ko.clone()).or(source.item.name_ko);
    let avatar_emoji = clean_optional_text(body.avatar_emoji.clone()).or(source.item.avatar_emoji);

    crate::db::agent_read::update_duplicate_agent_metadata(
        pool,
        &new_agent_id,
        &name,
        name_ko.as_deref(),
        avatar_emoji.as_deref(),
    )
    .await
    .map_err(AppError::database)?;

    if let Err(error) = update_duplicate_config_metadata(
        &new_agent_id,
        Some(&name),
        name_ko.as_deref(),
        avatar_emoji.as_deref(),
    ) {
        return Err(AppError::internal(error).with_code(ErrorCode::Config));
    }

    let agent = load_agent_pg(pool, &new_agent_id).await.ok().flatten();

    Ok((
        StatusCode::CREATED,
        Json(AgentDuplicateResponse {
            ok: true,
            duplicate: true,
            source_agent_id: id,
            new_agent_id,
            setup,
            agent,
        }),
    ))
}

pub(super) async fn delete_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<(StatusCode, Json<AgentDeleteResponse>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;
    match crate::db::agent_read::delete_agent_row(pool, &id).await {
        Ok(false) => Err(AppError::not_found("agent not found")),
        Ok(true) => {
            // #2050 P1 finding 1 — broadcast agent_deleted to other dashboards.
            crate::eventbus::emit_event(&state.broadcast_tx, "agent_deleted", json!({ "id": id }));
            Ok((StatusCode::OK, Json(AgentDeleteResponse { ok: true })))
        }
        Err(error) => Err(AppError::database(format!("{error}"))),
    }
}

#[derive(Deserialize)]
pub(super) struct ListSessionsQuery {
    restart_gate: Option<String>,
}

pub(super) async fn list_sessions(
    State(state): State<AppState>,
    Query(query): Query<ListSessionsQuery>,
) -> AppResult<(StatusCode, Json<SessionListResponse>)> {
    let Some(pool) = state.pg_pool_ref() else {
        return Err(AppError::new(
            StatusCode::OK,
            ErrorCode::Database,
            "postgres pool unavailable",
        ));
    };
    let rows = match crate::db::agent_read::list_open_session_rows(pool).await {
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
            let text = |key: &str| row.try_get::<Option<String>, _>(key).ok().flatten();
            let instance_id = text("instance_id");
            let owner = session_routing::session_owner_routing_status(
                instance_id.as_deref(),
                local_instance_id,
                &worker_nodes,
            );
            SessionListItem {
                id: row.try_get::<i64, _>("id").unwrap_or(0),
                session_key: text("session_key"),
                instance_id,
                agent_id: text("agent_id"),
                provider: text("provider"),
                status: text("status"),
                active_dispatch_id: text("active_dispatch_id"),
                model: text("model"),
                tokens: row.try_get::<i64, _>("tokens").unwrap_or(0),
                cwd: text("cwd"),
                last_heartbeat: text("last_heartbeat"),
                owner,
                restart: None,
            }
        })
        .collect();
    if query.restart_gate.as_deref() == Some("1") {
        for (session, row) in sessions.iter_mut().zip(&rows) {
            let channel = row
                .try_get::<Option<String>, _>("channel_id")
                .ok()
                .flatten();
            let key = session.session_key.as_deref().unwrap_or_default();
            let name = crate::domain::session_identity::tmux_name_from_session_key(key);
            let local_tmux = if session.owner.is_local
                && session.status.as_deref() == Some("turn_active")
                && let Some(name) = name
            {
                crate::services::discord::admin_host_guard::row_is_legacy_tmux(
                    pool,
                    session.provider.as_deref(),
                    channel.as_deref(),
                    key,
                    &name,
                )
                .await
            } else {
                false
            };
            session.restart = Some(SessionRestartGate {
                channel_id: channel,
                restart_gate_local_tmux: local_tmux,
            });
        }
    }

    Ok((StatusCode::OK, Json(SessionListResponse { sessions })))
}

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

    #[test]
    fn session_restart_gate_distinguishes_missing_fields_from_null_channel() {
        let mut row = dashboard_response::SessionListItem {
            id: 42,
            session_key: None,
            instance_id: None,
            agent_id: None,
            provider: None,
            status: None,
            active_dispatch_id: None,
            model: None,
            tokens: 0,
            cwd: None,
            last_heartbeat: None,
            owner: session_routing::session_owner_routing_status(None, None, &[]),
            restart: None,
        };
        let default = serde_json::to_value(&row).unwrap();
        assert!(default.get("channel_id").is_none());
        assert!(default.get("restart_gate_local_tmux").is_none());
        assert_eq!(default.get("session_key"), Some(&serde_json::Value::Null));
        assert_eq!(default["owner"]["scope"], "unknown_owner");
        row.restart = Some(dashboard_response::SessionRestartGate {
            channel_id: None,
            restart_gate_local_tmux: false,
        });
        let gate = serde_json::to_value(&row).unwrap();
        assert_eq!(gate.get("channel_id"), Some(&serde_json::Value::Null));
        assert_eq!(gate["restart_gate_local_tmux"], false);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn restart_gate_projection_preserves_default_bytes_and_non_tmux_rows_pg() {
        let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let tmux = ScriptedTmux::install();
        let (db, pool) = postgres().await;
        let config = crate::config::Config::default();
        let broadcast_tx = crate::eventbus::new_broadcast();
        let batch_buffer = crate::eventbus::spawn_batch_flusher(broadcast_tx.clone());
        let state = AppState {
            pg_pool: Some(pool.clone()),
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
                    crate::services::session_host::session_temp_path(&name, "host_kind"),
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

#[cfg(test)]
mod config_secret_tests {
    use crate::config::disk_write::test_support::*;

    #[test]
    fn duplicate_metadata_update_keeps_disk_secrets() {
        let root = tempfile::tempdir().unwrap();
        let _env = crate::config::test_env::set_agentdesk_root_for_test(root.path());
        let path = crate::runtime_layout::config_file_path(root.path());
        write_secret_config(&path, "agents:\n  - id: dup-agent\n    name: Dup\n");

        super::update_duplicate_config_metadata("dup-agent", Some("Renamed"), None, None).unwrap();

        assert_secrets_on_disk(&path);
        let saved = crate::config::load_from_path(&path).unwrap();
        assert_eq!(saved.agents[0].name, "Renamed");
    }
}
