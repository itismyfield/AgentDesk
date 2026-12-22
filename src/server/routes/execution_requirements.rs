use super::AppState;
use crate::error::{AppError, AppResult};
use crate::services::cluster::agent_execution_node::{self, AgentExecutionNode};
use crate::services::cluster::execution_requirements::{self, ExecutionRequirements};
use axum::{
    Json,
    extract::{Path, State},
};
use serde::Serialize;
use serde_json::{Value, json};

fn pool(state: &AppState) -> AppResult<&sqlx::PgPool> {
    state
        .pg_pool_ref()
        .ok_or_else(|| AppError::internal("postgres unavailable"))
}

fn internal(error: impl std::fmt::Display) -> AppError {
    AppError::internal(error.to_string())
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(crate) struct AgentExecutionNodeResponse {
    default_node_id: Option<String>,
    routing_enforced: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(crate) struct AgentExecutionNodeSaved {
    default_node_id: Option<String>,
}

pub(super) async fn get_node(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<Json<AgentExecutionNodeResponse>> {
    let pool = pool(&state)?;
    let node = agent_execution_node::get(pool, &id)
        .await
        .map_err(internal)?
        .ok_or_else(|| AppError::not_found("agent not found"))?;
    Ok(Json(AgentExecutionNodeResponse {
        default_node_id: node.default_node_id,
        routing_enforced:
            crate::services::cluster::intake_routing_config::effective_intake_routing_config()
                .mode_is_enforce(),
    }))
}

pub(super) async fn put_node(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(policy): Json<AgentExecutionNode>,
) -> AppResult<Json<AgentExecutionNodeSaved>> {
    policy.validate().map_err(AppError::bad_request)?;
    let pool = pool(&state)?;
    if let Some(node) = &policy.default_node_id {
        if !crate::services::cluster::intake_routing_config::effective_intake_routing_config()
            .mode_is_enforce()
        {
            return Err(AppError::bad_request(
                "default execution node requires enforce intake routing",
            ));
        }
        let exists = agent_execution_node::node_registered(pool, node)
            .await
            .map_err(internal)?;
        if !exists {
            return Err(AppError::bad_request("unknown node instance ID"));
        }
    }
    let updated = agent_execution_node::set(pool, &id, &policy)
        .await
        .map_err(internal)?;
    if !updated {
        return Err(AppError::not_found("agent not found"));
    }
    Ok(Json(AgentExecutionNodeSaved {
        default_node_id: policy.default_node_id,
    }))
}

pub(super) async fn get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let pool = pool(&state)?;
    let policy = execution_requirements::get(pool, &id)
        .await
        .map_err(internal)?;
    Ok(Json(
        json!({"execution_requirements":policy.ok_or_else(|| AppError::not_found("agent not found"))?}),
    ))
}

pub(super) async fn put(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(value): Json<Value>,
) -> AppResult<Json<Value>> {
    let policy = ExecutionRequirements::parse(value).map_err(AppError::bad_request)?;
    let value = serde_json::to_value(policy).map_err(internal)?;
    let pool = pool(&state)?;
    let updated = execution_requirements::set(pool, &id, &value)
        .await
        .map_err(internal)?;
    if !updated {
        return Err(AppError::not_found("agent not found"));
    }
    Ok(Json(json!({"execution_requirements":value})))
}
