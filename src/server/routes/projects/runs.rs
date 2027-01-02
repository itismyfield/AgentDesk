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
use crate::db::projects::{conflict, runs, session_seat};
use crate::db::session_agent_resolution::{SessionAgentEvidence, try_resolve_session_agent_pg};
use crate::domain::ids::ChannelId;
use crate::domain::pipeline::{NODE_STRAINED, Run};
use crate::error::{AppError, AppResult};
use crate::services::chat::decisions::project;
use crate::services::chat::session_runtime::known_thread_parent;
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
        || report.get("choice").is_some()
        || report["forward"] == true
    {
        let saved = project::submit(pool, config, id, &actor, token, report, owner);
        return Ok(json_result(saved.await)?.into_response());
    }
    use crate::services::git::worktree_resolver::{clean_review, missing_files};
    let missing = |repo, paths| missing_files(config, repo, paths);
    let checks = (clean_review, missing);
    let source = runs::Submission::Token(token);
    let sent = runs::submit(pool, workspaces, id, source, report, &actor, checks).await;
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
    reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    holders: Option<String>,
}

async fn seat_answer(
    pool: &sqlx::PgPool,
    resource: String,
    held: bool,
    waits: Option<&'static str>,
) -> AppResult<Json<ProjectRunResourceResponse>> {
    let holders = match held {
        true => None,
        false => session_seat::holders(pool, &resource)
            .await
            .map_err(error)?,
    };
    Ok(Json(ProjectRunResourceResponse {
        resource,
        held,
        reason: waits.filter(|_| !held),
        holders,
    }))
}

async fn strained(scope: &Scope, node: Option<&str>) -> AppResult<bool> {
    let Some(node) = node else {
        tracing::warn!("project resource computer not found");
        return Ok(false);
    };
    node_strained(&scope.pool, &scope.config, node)
        .await
        .map_err(|failure| {
            tracing::warn!(%failure, "project resource load unavailable");
            AppError::database("project resource load unavailable")
        })
}

fn wait_reason(action: session_seat::SeatAction, strained: bool) -> Option<&'static str> {
    let reason = if strained { NODE_STRAINED } else { "resource" };
    (action == session_seat::SeatAction::Acquire).then_some(reason)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionResourceInput {
    execution: String,
    resource: String,
    action: session_seat::SeatAction,
}

pub async fn session_resource(
    scope: Scope,
    Author(actor, is_agent): Author,
    body: Body<SessionResourceInput>,
) -> AppResult<Json<ProjectRunResourceResponse>> {
    let body = strict_body(body)?;
    let session = session_seat::live_session(&scope.pool, &body.execution)
        .await
        .map_err(error)?;
    let thread = session.channel.parse().unwrap_or_default();
    let parent = known_thread_parent(ChannelId::new(thread)).map(|id| id.to_string());
    let evidence = SessionAgentEvidence {
        session_key: Some(&session.key),
        channel_id: Some(&session.channel),
        parent_channel_id: parent.as_deref(),
        ..Default::default()
    };
    let agent = try_resolve_session_agent_pg(&scope.pool, evidence)
        .await
        .map_err(AppError::database)?;
    if !is_agent || agent.as_ref() != Some(&actor) {
        let rule = "이 세션을 맡은 에이전트가 아닙니다.";
        return Err(error(conflict("session_mismatch", rule)));
    }
    let node_strained = body.action == session_seat::SeatAction::Acquire
        && strained(&scope, session.node.as_deref()).await?;
    let request = session_seat::AgentSeatRequest {
        session: &session,
        execution: &body.execution,
        agent: &actor,
        resource: &body.resource,
        action: body.action,
        node_strained,
    };
    let seats = &scope.config.projects.resources;
    let held = session_seat::agent_seat(&scope.pool, seats, request)
        .await
        .map_err(error)?;
    let waits = wait_reason(body.action, node_strained);
    seat_answer(&scope.pool, body.resource, held, waits).await
}

pub async fn resource(
    scope: Scope,
    Author(actor, _): Author,
    Path(run): Path<Uuid>,
    body: Body<ResourceInput>,
) -> AppResult<Json<ProjectRunResourceResponse>> {
    let body = strict_body(body)?;
    let acquire = body.action == session_seat::SeatAction::Acquire;
    let node_strained = acquire
        && match session_seat::target(&scope.pool, run, &body.token, &body.resource, THREADS)
            .await
            .map_err(error)?
        {
            session_seat::SeatTarget::Held => false,
            session_seat::SeatTarget::Node(node) => strained(&scope, node.as_deref()).await?,
        };
    let waits = wait_reason(body.action, node_strained);
    let request = session_seat::SeatRequest {
        run,
        token: &body.token,
        resource: &body.resource,
        action: body.action,
        node_strained,
    };
    let (workspaces, seats) = (&scope.config.workspaces, &scope.config.projects.resources);
    let held = session_seat::session_seat(&scope.pool, workspaces, seats, request, &actor)
        .await
        .map_err(error)?;
    seat_answer(&scope.pool, body.resource, held, waits).await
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
