use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde_json::Value;

use super::{AppState, pg_pool};
use crate::cluster_join::{PostgresTarget, tailnet_url, valid_id};
use crate::error::{AppError, AppResult};
use crate::services::cluster::{node_registry, session_routing::resolve_worker_api_base_url};
use crate::services::onboarding as service;
use axum::{http::header::CACHE_CONTROL, response::IntoResponse};
use serde::Serialize;

pub async fn status(
    state: State<AppState>,
) -> AppResult<(StatusCode, Json<service::OnboardingConnectionStatus>)> {
    service::status(&state).await
}

pub async fn draft_get(
    state: State<AppState>,
) -> AppResult<(StatusCode, Json<service::OnboardingDraftResponse>)> {
    service::draft_get(&state).await
}

pub async fn draft_put(
    body: Json<service::OnboardingDraft>,
) -> AppResult<(StatusCode, Json<service::OnboardingDraftSavedResponse>)> {
    service::draft_put(body.0).await
}

pub async fn draft_delete() -> AppResult<(StatusCode, Json<service::OnboardingDraftDeletedResponse>)>
{
    service::draft_delete().await
}

pub async fn validate_token(
    body: Json<service::ValidateTokenBody>,
) -> (StatusCode, Json<service::OnboardingValidateTokenResponse>) {
    service::validate_token(body.0).await
}

pub async fn channels(
    Query(query): Query<service::ChannelsQuery>,
) -> AppResult<(StatusCode, Json<service::OnboardingChannelsResponse>)> {
    service::channels(query).await
}

pub async fn channels_post(
    body: Json<service::ChannelsBody>,
) -> AppResult<(StatusCode, Json<service::OnboardingChannelsResponse>)> {
    service::channels_post(body.0).await
}

pub async fn complete(
    state: State<AppState>,
    body: Json<service::CompleteBody>,
) -> (StatusCode, Json<Box<service::OnboardingCompleteResponse>>) {
    service::complete(&state, body.0).await
}

pub async fn check_provider(
    body: Json<service::CheckProviderBody>,
) -> (StatusCode, Json<service::OnboardingProviderCheckResponse>) {
    service::check_provider(body.0).await
}

pub async fn generate_prompt(
    body: Json<service::GeneratePromptBody>,
) -> (StatusCode, Json<service::OnboardingPromptResponse>) {
    service::generate_prompt(body.0).await
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum JoinInstructions {
    Ready {
        hub_instance_id: String,
        hub_tailnet_origin: String,
        postgres: PostgresTarget,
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

fn guide(state: &AppState, nodes: &[Value], postgres: Option<PostgresTarget>) -> JoinInstructions {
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
    let Some(postgres) = postgres else {
        return JoinInstructions::PostgresTargetUnavailable;
    };
    let origin = origin.origin().ascii_serialization();
    JoinInstructions::Ready {
        hub_instance_id: id.to_owned(),
        hub_tailnet_origin: origin.clone(),
        postgres,
        trusted_forward_origin: origin,
    }
}

#[cfg(test)]
mod join_tests;
