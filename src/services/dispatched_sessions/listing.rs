use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};

use crate::app_state::AppState;
use crate::db::dispatched_sessions as dispatched_sessions_db;
use crate::db::dispatched_sessions::SessionListingMode;
use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
use crate::db::session_agent_resolution::{
    normalize_thread_channel_id, parse_thread_channel_id_from_session_key,
};
use crate::domain::session_identity::tmux_name_from_session_key;
use crate::error::{AppError, AppResult};
use crate::services::session_activity::SessionActivityResolver;
use adk_runtime::services::dashboard_response::SessionOwnerResponse;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
pub struct ListDispatchedSessionsQuery {
    #[serde(rename = "includeMerged")]
    pub include_merged: Option<String>,
    pub view: Option<String>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct DispatchedSessionListResponse {
    sessions: Vec<DashboardDispatchedSession>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
struct DashboardDispatchedSession {
    agent_id: Option<String>,
    avatar_emoji: String,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    backend: Option<String>,
    connected_at: Option<i64>,
    cwd: Option<String>,
    id: String,
    instance_id: Option<String>,
    last_heartbeat: Option<String>,
    last_seen_at: Option<String>,
    linked_agent_id: Option<String>,
    model: Option<String>,
    name: Option<String>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    owner: Option<SessionOwnerResponse>,
    provider: Option<String>,
    recovery_identifiers: DashboardRecoveryIdentifiers,
    resolved_thread_channel_id: Option<String>,
    session_info: Option<String>,
    session_info_raw: Option<String>,
    status_raw: Option<String>,
    session_key: Option<String>,
    sprite_number: Option<i64>,
    status: String,
    thread_channel_id: Option<String>,
    tmux_session: Option<String>,
    tokens: i64,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
struct DashboardRecoveryIdentifiers {
    session_key: Option<String>,
    thread_channel_id: Option<String>,
    tmux_session: Option<String>,
}

pub async fn list_dispatched_sessions<R>(
    State(state): State<AppState<R>>,
    Query(params): Query<ListDispatchedSessionsQuery>,
    turn_busy: fn(Option<&str>) -> Option<bool>,
) -> AppResult<(StatusCode, Json<impl serde::Serialize>)> {
    let mode = match (params.view.as_deref(), params.include_merged.as_deref()) {
        (Some("live"), _) => SessionListingMode::Live,
        (_, Some("1")) => SessionListingMode::IncludeMerged,
        _ => SessionListingMode::Working,
    };
    let pool = state.database_pool()?;
    let mut sessions = list_dispatched_sessions_with_mode_pg(pool, mode, turn_busy)
        .await
        .map_err(AppError::database)?;
    let worker_nodes = match crate::services::cluster::node_registry::list_worker_nodes(
        pool,
        state.config.cluster.lease_ttl_secs.max(1),
    )
    .await
    {
        Ok(nodes) => nodes,
        Err(error) => {
            tracing::warn!(
                "failed to list worker nodes for dispatched session owner routing: {error}"
            );
            Vec::new()
        }
    };
    for session in &mut sessions {
        session.owner = Some(
            crate::services::cluster::session_routing::session_owner_routing_status(
                session.instance_id.as_deref(),
                state.cluster_instance_id.as_deref(),
                &worker_nodes,
            ),
        );
    }
    Ok((
        StatusCode::OK,
        Json(DispatchedSessionListResponse { sessions }),
    ))
}

pub async fn list_dispatched_sessions_pg(
    pool: &sqlx::PgPool,
    include_all: bool,
) -> Result<Vec<serde_json::Value>, String> {
    let mode = if include_all {
        SessionListingMode::IncludeMerged
    } else {
        SessionListingMode::Working
    };
    list_dispatched_sessions_with_mode_pg(pool, mode, |_| None)
        .await?
        .into_iter()
        .map(|session| serde_json::to_value(session).map_err(|error| error.to_string()))
        .collect()
}

async fn list_dispatched_sessions_with_mode_pg(
    pool: &sqlx::PgPool,
    mode: SessionListingMode,
    turn_busy: fn(Option<&str>) -> Option<bool>,
) -> Result<Vec<DashboardDispatchedSession>, String> {
    let snapshots =
        dispatched_sessions_db::list_dispatched_session_snapshots_pg(pool, mode).await?;
    let mut resolver = SessionActivityResolver::new();
    let mut sessions = Vec::with_capacity(snapshots.len());
    for row in snapshots {
        let last_heartbeat = row.last_heartbeat.map(|value| value.to_rfc3339());
        let session_key = row.session_key.as_deref();
        let tmux_session = session_key.and_then(tmux_name_from_session_key);
        let thread = row.thread_channel_id.as_deref();
        let resolved_thread_channel_id = normalize_thread_channel_id(thread)
            .or_else(|| session_key.and_then(parse_thread_channel_id_from_session_key));

        let status = row.status.as_deref();
        let mut effective = resolver.resolve(status, last_heartbeat.as_deref());
        if mode == SessionListingMode::Live {
            let channel = thread
                .or(row.channel_id.as_deref())
                .or(resolved_thread_channel_id.as_deref());
            effective.apply_presence(status, turn_busy(channel));
        }
        if mode == SessionListingMode::Working && !effective.is_working {
            continue;
        }

        let backend = match HostedRecord::decode(row.hosted_execution.as_ref()) {
            HostedRecord::Known(run) if run.state != HostedState::Retired => {
                run.location.map(|at| at.host)
            }
            _ => None,
        };

        sessions.push(DashboardDispatchedSession {
            agent_id: row.agent_id.clone(),
            avatar_emoji: row.avatar_emoji.unwrap_or_else(|| "\u{1F916}".to_string()),
            backend,
            connected_at: None,
            cwd: row.cwd,
            id: row.id.to_string(),
            instance_id: row.instance_id,
            last_heartbeat: last_heartbeat.clone(),
            last_seen_at: last_heartbeat,
            linked_agent_id: row.agent_id,
            model: row.model,
            name: row.session_key.clone(),
            owner: None,
            provider: row.provider,
            recovery_identifiers: DashboardRecoveryIdentifiers {
                session_key: row.session_key.clone(),
                thread_channel_id: resolved_thread_channel_id.clone(),
                tmux_session: tmux_session.clone(),
            },
            resolved_thread_channel_id,
            session_info: row.session_info.clone(),
            session_info_raw: row.session_info,
            status_raw: row.status,
            session_key: row.session_key,
            sprite_number: row.sprite_number,
            status: effective.status.to_owned(),
            thread_channel_id: row.thread_channel_id,
            tmux_session,
            tokens: row.tokens,
        });
    }

    Ok(sessions)
}
