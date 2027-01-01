use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{Author, Body, Scope, error, json_result, strict_body};
use crate::db::projects::evals::{self, EvalInput};
use crate::db::projects::{runs, session_seat};
use crate::domain::pipeline::{NODE_STRAINED, Run};
use crate::error::{AppError, AppResult};
use crate::services::chat::decisions::project;
use crate::services::project_engine::{agent::THREADS, tool::node_strained, work::brief};

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectRunsResponse {
    runs: Vec<Run>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectRunDetailResponse {
    run: Run,
    work: Value,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectRunSubmitResponse {
    accepted: bool,
    run: Run,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectEvalBatchResponse {
    batch: Uuid,
}

#[derive(Deserialize)]
pub struct Listed {
    stage: Option<String>,
    since: Option<DateTime<Utc>>,
}

pub async fn list(
    scope: Scope,
    Query(query): Query<Listed>,
) -> AppResult<Json<ProjectRunsResponse>> {
    let listed = runs::since(&scope.pool, query.stage.as_deref(), query.since).await;
    json_result(listed.map(|runs| ProjectRunsResponse { runs }))
}

pub async fn receipt(
    State(site): State<super::Site>,
    Path(id): Path<Uuid>,
) -> Result<Json<bool>, StatusCode> {
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;
    let pool = site.pool.as_ref().ok_or(unavailable)?;
    let run = runs::get(pool, id).await.map_err(|_| unavailable)?;
    if run.node_id.as_ref() != Some(&site.node) {
        return Err(StatusCode::CONFLICT);
    }
    let bot = site.bots.as_deref().ok_or(unavailable)?;
    crate::services::project_engine::agent::local_receipt(pool, &run, bot)
        .await
        .map(Json)
        .map_err(|_| unavailable)
}

pub async fn get(scope: Scope, Path(id): Path<Uuid>) -> AppResult<Json<ProjectRunDetailResponse>> {
    let run = runs::get(&scope.pool, id).await.map_err(error)?;
    let open = runs::look(&scope.pool, &scope.config.workspaces, id).await;
    let url = scope.config.server.local_base_url();
    let work = brief(&open.map_err(error)?, &run, &url);
    Ok(Json(ProjectRunDetailResponse { run, work }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Submit {
    owner: Option<String>,
    token: Option<String>,
    report: Value,
}

pub async fn submit(
    scope: Scope,
    Author(actor, _): Author,
    Path(id): Path<Uuid>,
    body: Body<Submit>,
) -> AppResult<Response> {
    let body = strict_body(body)?;
    let workspaces = &scope.config.workspaces;
    let token = body.token.as_deref();
    let (pool, config, report) = (&scope.pool, &scope.config, &body.report);
    let owner = body.owner.as_deref().unwrap_or_default();
    if report.get("goal_review").is_some()
        || report.get("rule_review").is_some()
        || report.get("decision").is_some()
        || report.get("hold_choice").is_some()
        || report["choice"] == "retry"
    {
        let saved = project::submit(pool, config, id, &actor, token, report, owner);
        return Ok(json_result(saved.await)?.into_response());
    }
    use crate::services::git::worktree_resolver::clean_review;
    let source = runs::Submission::Token(token);
    let sent = runs::submit(pool, workspaces, id, source, report, &actor, clean_review).await;
    let (accepted, _) = sent.map_err(error)?;
    let run = runs::get(&scope.pool, id).await.map_err(error)?;
    Ok(Json(ProjectRunSubmitResponse { accepted, run }).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceInput {
    token: String,
    resource: String,
    action: session_seat::SeatAction,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectRunResourceResponse {
    resource: String,
    held: bool,
    reason: Option<String>,
}

pub async fn resource(
    scope: Scope,
    Author(actor, _): Author,
    Path(run): Path<Uuid>,
    body: Body<ResourceInput>,
) -> AppResult<Json<ProjectRunResourceResponse>> {
    let body = strict_body(body)?;
    let acquire = body.action == session_seat::SeatAction::Acquire;
    let strained = if acquire {
        match session_seat::target(&scope.pool, run, &body.token, &body.resource, THREADS)
            .await
            .map_err(error)?
        {
            session_seat::SeatTarget::Held => {
                return Ok(Json(ProjectRunResourceResponse {
                    resource: body.resource,
                    held: true,
                    reason: None,
                }));
            }
            session_seat::SeatTarget::Node(Some(node)) => {
                node_strained(&scope.pool, &scope.config, &node)
                    .await
                    .map_err(|failure| {
                        tracing::warn!(%failure, "project resource load unavailable");
                        AppError::database("project resource load unavailable")
                    })?
            }
            session_seat::SeatTarget::Node(None) => {
                tracing::warn!(%run, "project resource computer not found");
                false
            }
        }
    } else {
        false
    };
    let request = session_seat::SeatRequest {
        run,
        token: &body.token,
        resource: &body.resource,
        action: body.action,
        node_strained: strained,
    };
    let (workspaces, seats) = (&scope.config.workspaces, &scope.config.projects.resources);
    let held = session_seat::session_seat(&scope.pool, workspaces, seats, request, &actor)
        .await
        .map_err(error)?;
    let reason = if strained { NODE_STRAINED } else { "resource" };
    Ok(Json(ProjectRunResourceResponse {
        resource: body.resource,
        held,
        reason: (acquire && !held).then(|| reason.to_owned()),
    }))
}

pub async fn evaluate(
    scope: Scope,
    Author(actor, _): Author,
    Path(id): Path<String>,
    body: Body<EvalInput>,
) -> AppResult<(StatusCode, Json<ProjectEvalBatchResponse>)> {
    let (pool, workspaces) = (&scope.pool, &scope.config.workspaces);
    let batch = evals::create(pool, workspaces, &id, strict_body(body)?, &actor).await;
    Ok((
        StatusCode::CREATED,
        json_result(batch.map(|batch| ProjectEvalBatchResponse { batch }))?,
    ))
}

pub async fn evaluated(
    scope: Scope,
    Path(id): Path<String>,
) -> AppResult<Json<evals::ProjectEvalReportResponse>> {
    let report = evals::report(&scope.pool, &id).await;
    json_result(report)
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectTimelineResponse {
    items: Vec<runs::ProjectTimelineItem>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timeline {
    workspace: Option<String>,
    project: Option<String>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
}

pub async fn timeline(
    scope: Scope,
    Query(query): Query<Timeline>,
) -> AppResult<Json<ProjectTimelineResponse>> {
    let items = runs::timeline(
        &scope.pool,
        query.workspace.as_deref(),
        query.project.as_deref(),
        query.from,
        query.to,
    )
    .await;
    json_result(items.map(|items| ProjectTimelineResponse { items }))
}
