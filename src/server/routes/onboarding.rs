use axum::{Json, extract::State};
use serde_json::Value;

use super::{AppState, pg_pool, respond::Reply};
use crate::cluster_join::{PostgresTarget, PostgresTunnel, tailnet_url, valid_id};
use crate::error::{AppError, AppResult};
use crate::services::cluster::{node_registry, session_routing::resolve_worker_api_base_url};
use crate::services::onboarding as service;
use crate::services::onboarding::engine::{
    InstallEngineBody, OnboardingEngineInstallResponse, OnboardingEnginesResponse,
};
use crate::services::onboarding::memory::{MemoryBody, OnboardingMemoryResponse};
use axum::{http::header::CACHE_CONTROL, response::IntoResponse};
use serde::Serialize;

pub async fn status(
    state: State<AppState>,
) -> AppResult<Reply<service::OnboardingConnectionStatus>> {
    service::status(state.pg_pool_ref(), &state.config).await
}

pub async fn draft_get(
    state: State<AppState>,
) -> AppResult<Reply<service::OnboardingDraftResponse>> {
    service::draft_get(state.pg_pool_ref()).await
}

pub async fn complete(
    state: State<AppState>,
    body: Json<service::CompleteBody>,
) -> Reply<Box<service::OnboardingCompleteResponse>> {
    service::complete(state.pg_pool_ref(), &state.config, body.0).await
}

pub async fn draft_put(
    Json(body): Json<service::OnboardingDraft>,
) -> AppResult<Reply<service::OnboardingDraftSavedResponse>> {
    service::draft_put(body).await
}

pub async fn draft_delete() -> AppResult<Reply<service::OnboardingDraftDeletedResponse>> {
    service::draft_delete().await
}

pub async fn validate_token(
    Json(body): Json<service::ValidateTokenBody>,
) -> Reply<service::OnboardingValidateTokenResponse> {
    service::validate_token(body).await
}

pub async fn channels_post(
    Json(body): Json<service::ChannelsBody>,
) -> AppResult<Reply<service::OnboardingChannelsResponse>> {
    service::channels_post(body).await
}

pub async fn check_provider(
    Json(body): Json<service::CheckProviderBody>,
) -> Reply<service::OnboardingProviderCheckResponse> {
    service::check_provider(body).await
}

pub async fn engines(State(state): State<AppState>) -> AppResult<Json<OnboardingEnginesResponse>> {
    let mut status = service::steps::environment(state.pg_pool_ref())
        .await
        .map_err(AppError::internal)?;
    status
        .programs
        .extend(service::dependencies::optional_statuses().await);
    Ok(Json(status))
}

pub async fn install_engine(
    Json(body): Json<InstallEngineBody>,
) -> AppResult<Json<OnboardingEngineInstallResponse>> {
    let run = move || service::engine::install(&body.engine);
    let installed = tokio::task::spawn_blocking(run).await;
    Ok(Json(
        installed.map_err(|error| AppError::internal(error.to_string()))?,
    ))
}

pub async fn memory_get() -> Json<OnboardingMemoryResponse> {
    Json(service::memory::status().await)
}

pub async fn memory_post(Json(body): Json<MemoryBody>) -> Json<OnboardingMemoryResponse> {
    Json(service::steps::choose_memory(body).await)
}

pub async fn generate_prompt(
    Json(body): Json<service::GeneratePromptBody>,
) -> Reply<service::OnboardingPromptResponse> {
    service::generate_prompt(body).await
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum JoinInstructions {
    Ready {
        hub_instance_id: String,
        hub_tailnet_origin: String,
        postgres: PostgresTarget,
        postgres_tunnel: Option<PostgresTunnel>,
        trusted_forward_origin: String,
    },
    ClusterDisabled,
    HubUnavailable,
    TailnetOriginUnavailable,
    PostgresTargetUnavailable,
}

pub(crate) async fn join_instructions(
    State(state): State<AppState>,
) -> AppResult<impl IntoResponse> {
    let config = &state.config.cluster;
    let instructions = if config.enabled {
        let pool = pg_pool(&state)?;
        let nodes = node_registry::list_worker_nodes(pool, config.lease_ttl_secs)
            .await
            .map_err(|_| AppError::internal("cluster registry unavailable"))?;
        let (listen_addresses, port): (String, i32) = sqlx::query_as(
            "SELECT current_setting('listen_addresses'), current_setting('port')::int4",
        )
        .fetch_one(pool)
        .await
        .map_err(|_| AppError::internal("shared database address unavailable"))?;
        let postgres = PostgresTarget::shared(&pool.connect_options(), &listen_addresses, port);
        guide(&state, &nodes, postgres)
    } else {
        JoinInstructions::ClusterDisabled
    };
    Ok(([(CACHE_CONTROL, "no-store")], Json(instructions)))
}

fn guide(
    state: &AppState,
    nodes: &[Value],
    postgres: Option<(PostgresTarget, Option<PostgresTunnel>)>,
) -> JoinInstructions {
    let config = &state.config.cluster;
    let Some(hub) = node_registry::online_hub(nodes) else {
        return JoinInstructions::HubUnavailable;
    };
    let Some(id) = hub["instance_id"].as_str().filter(|id| valid_id(id)) else {
        return JoinInstructions::HubUnavailable;
    };
    let configured = if state.cluster_instance_id.as_deref() == Some(id) {
        resolve_worker_api_base_url(config)
    } else {
        config
            .nodes
            .get(id)
            .and_then(|node| node.trusted_forward_origin.clone())
    };
    let Some(origin) = configured
        .as_deref()
        .and_then(tailnet_url)
        .filter(|origin| {
            hub["api_base_url"].as_str().and_then(tailnet_url).as_ref() == Some(origin)
        })
    else {
        return JoinInstructions::TailnetOriginUnavailable;
    };
    let Some((postgres, postgres_tunnel)) = postgres else {
        return JoinInstructions::PostgresTargetUnavailable;
    };
    let origin = origin.origin().ascii_serialization();
    JoinInstructions::Ready {
        hub_instance_id: id.to_owned(),
        hub_tailnet_origin: origin.clone(),
        postgres,
        postgres_tunnel,
        trusted_forward_origin: origin,
    }
}

#[cfg(test)]
mod join_tests;
