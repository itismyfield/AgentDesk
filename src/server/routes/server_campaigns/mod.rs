use axum::{
    Json,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::StatusCode,
    response::Response,
};
use chrono::Utc;
use serde_json::{Value, json};

use super::AppState;
use crate::{
    db::server_campaigns as store,
    domain::campaign::model::{CampaignState, Command, CommandEnvelope},
    error::{AppError, AppResult, ErrorCode},
    services::campaign_execution::{commands, view},
};

#[cfg(not(feature = "test-support"))]
mod dto;
#[cfg(feature = "test-support")]
pub mod dto;
pub(super) mod pipeline;
#[cfg(not(feature = "test-support"))]
mod protocol;
#[cfg(feature = "test-support")]
pub mod protocol;
use dto::*;
use protocol::{body, id, store_error};

macro_rules! __adk_probe_item_27_1 {
    ($__vis0:vis) => {
$__vis0 const BODY_LIMIT_BYTES: usize = 2 * 1024 * 1024;
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_27_1!(pub(super));
#[cfg(feature = "test-support")]
__adk_probe_item_27_1!(pub);

fn pool(state: &AppState) -> AppResult<&sqlx::PgPool> {
    state.pg_pool_ref().ok_or_else(|| {
        AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Database,
            "canonical PostgreSQL pool unavailable",
        )
    })
}

fn document(state: &CampaignState, view: view::ServerCampaignView<'_>) -> Value {
    json!({"definition": state.definition.input(), "view": view})
}

/// A campaign picker's document: node definitions, node views, sessions and
/// unreconciled actions are dropped and counted instead.
fn summary_document(state: &CampaignState, as_of: chrono::DateTime<Utc>) -> Value {
    let full = view::view(state, as_of);
    let mut node_counts = std::collections::BTreeMap::<String, usize>::new();
    for node in &full.nodes {
        if let Value::String(disposition) = json!(node.runtime.state.disposition) {
            *node_counts.entry(disposition).or_default() += 1;
        }
    }
    let counts = [
        ("node_total", json!(full.nodes.len())),
        ("node_counts", json!(node_counts)),
        ("session_count", json!(full.sessions.len())),
        (
            "unreconciled_action_count",
            json!(full.unreconciled_actions.len()),
        ),
    ];
    let mut definition = json!(state.definition.input());
    let mut view = json!(full);
    if let Some(definition) = definition.as_object_mut() {
        definition.remove("nodes");
    }
    if let Some(view) = view.as_object_mut() {
        for dropped in ["nodes", "sessions", "unreconciled_actions"] {
            view.remove(dropped);
        }
        view.extend(counts.map(|(key, value)| (key.to_string(), value)));
    }
    json!({"definition": definition, "view": view})
}

pub(super) async fn list(
    State(state): State<AppState>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> AppResult<Json<Value>> {
    let Query(query) = query.map_err(|error| AppError::bad_request(error.body_text()))?;
    if !(1..=100).contains(&query.limit) || query.offset < 0 {
        return Err(AppError::bad_request(
            "limit must be 1..100 and offset nonnegative",
        ));
    }
    let pool = pool(&state)?;
    let campaigns = store::list(pool, query.limit, query.offset)
        .await
        .map_err(store_error)?;
    let as_of = Utc::now();
    let documents: Vec<_> = match query.view {
        ListView::Full => {
            let mut views: Vec<_> = campaigns
                .iter()
                .map(|state| view::view(state, as_of))
                .collect();
            fill_approval_opening_times(pool, &mut views).await?;
            campaigns
                .iter()
                .zip(views)
                .map(|(state, view)| document(state, view))
                .collect()
        }
        ListView::Summary => campaigns
            .iter()
            .map(|state| summary_document(state, as_of))
            .collect(),
    };
    Ok(Json(json!({"campaigns": documents})))
}

pub(super) async fn detail(
    State(state): State<AppState>,
    Path(campaign_id): Path<String>,
    query: Result<Query<DetailQuery>, QueryRejection>,
) -> AppResult<Json<Value>> {
    id(&campaign_id)?;
    let Query(_) = query.map_err(|error| AppError::bad_request(error.body_text()))?;
    let pool = pool(&state)?;
    let campaign = store::get(pool, &campaign_id)
        .await
        .map_err(store_error)?
        .ok_or_else(|| AppError::not_found("server campaign not found"))?;
    let mut view = view::view(&campaign, Utc::now());
    fill_approval_opening_times(pool, std::slice::from_mut(&mut view)).await?;
    Ok(Json(json!({"campaign": document(&campaign, view)})))
}

pub(super) async fn create(
    State(state): State<AppState>,
    input: Result<Json<Create>, JsonRejection>,
) -> AppResult<Response> {
    let input = body(input)?;
    protocol::key(&input.idempotency_key)?;
    id(&input.id)?;
    protocol::saved(
        commands::create(
            pool(&state)?,
            &input.id,
            &input.definition,
            &input.idempotency_key,
            Utc::now(),
            protocol::created,
        )
        .await
        .map_err(store_error)?,
    )
}

pub(super) async fn edit(
    State(state): State<AppState>,
    Path(campaign_id): Path<String>,
    input: Result<Json<Edit>, JsonRejection>,
) -> AppResult<Response> {
    id(&campaign_id)?;
    let input = body(input)?;
    protocol::key(&input.idempotency_key)?;
    protocol::revision(input.expected_definition_revision)?;
    let envelope = CommandEnvelope {
        idempotency_key: input.idempotency_key,
        observed_at: Utc::now(),
        command: Command::EditDefinition {
            expected_revision: input.expected_definition_revision,
            definition: input.definition,
            change: input.change,
        },
    };
    protocol::saved(
        commands::execute(pool(&state)?, &campaign_id, &envelope, protocol::edited)
            .await
            .map_err(store_error)?,
    )
}

pub(super) async fn command(
    State(state): State<AppState>,
    Path(campaign_id): Path<String>,
    input: Result<Json<CommandRequest>, JsonRejection>,
) -> AppResult<Response> {
    id(&campaign_id)?;
    let input = body(input)?;
    protocol::key(&input.idempotency_key)?;
    let envelope = CommandEnvelope {
        idempotency_key: input.idempotency_key,
        observed_at: Utc::now(),
        command: input.command.into_domain()?,
    };
    protocol::saved(
        commands::execute(pool(&state)?, &campaign_id, &envelope, protocol::commanded)
            .await
            .map_err(store_error)?,
    )
}

pub(super) async fn events(
    State(state): State<AppState>,
    Path(campaign_id): Path<String>,
    query: Result<Query<EventsQuery>, QueryRejection>,
) -> AppResult<Json<Value>> {
    id(&campaign_id)?;
    let Query(query) = query.map_err(|error| AppError::bad_request(error.body_text()))?;
    if !(1..=500).contains(&query.limit)
        || query.after < 0
        || query
            .run_id
            .as_ref()
            .is_some_and(|run| !crate::domain::campaign::definition::valid_id(run))
    {
        return Err(AppError::bad_request("invalid event pagination or run_id"));
    }
    let pool = pool(&state)?;
    store::get(pool, &campaign_id)
        .await
        .map_err(store_error)?
        .ok_or_else(|| AppError::not_found("server campaign not found"))?;
    Ok(Json(
        json!({"events": store::events(pool, &campaign_id, query.run_id.as_deref(), query.after, query.limit).await.map_err(store_error)?}),
    ))
}

macro_rules! __adk_probe_item_221_1 {
    ($__vis0:vis) => {
$__vis0 async fn fill_approval_opening_times(
    pool: &sqlx::PgPool,
    views: &mut [view::ServerCampaignView<'_>],
) -> AppResult<()> {
    let requests: Vec<_> = views
        .iter()
        .flat_map(|view| {
            view.nodes.iter().filter_map(|node| {
                Some(store::ApprovalOpeningRequest {
                    campaign_id: view.campaign_id,
                    event_sequence: view.last_event_sequence,
                    binding: node.runtime.pending_gate.as_ref()?.binding?,
                })
            })
        })
        .collect();
    let times = store::approval_opening_times(pool, &requests)
        .await
        .map_err(store_error)?;
    for view in views {
        if let Some(openings) = times.get(view.campaign_id) {
            for node in &mut view.nodes {
                node.runtime.wait_started_at = openings.get(node.id).copied();
            }
        }
    }
    Ok(())
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_221_1!();
#[cfg(feature = "test-support")]
__adk_probe_item_221_1!(pub);

#[cfg(test)]
mod http_tests;

#[cfg(test)]
mod decision_tests;
