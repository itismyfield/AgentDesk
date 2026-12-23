use axum::Json;
use axum::extract::{Path, Query};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Author, Body, Reply, Scope, error, ok, strict_body};
use crate::db::projects::evals::{self, EvalInput};
use crate::db::projects::runs;
use crate::domain::pipeline::Owner;
use crate::error::AppResult;
use crate::services::project_engine::work::brief;

#[derive(Deserialize)]
pub struct Listed {
    stage: Option<String>,
    since: Option<DateTime<Utc>>,
}

pub async fn list(scope: Scope, Query(query): Query<Listed>) -> AppResult<Reply> {
    let listed = runs::since(&scope.pool, query.stage.as_deref(), query.since).await;
    Ok(ok(json!({"runs": listed.map_err(error)?})))
}

pub async fn get(scope: Scope, Path(id): Path<Uuid>) -> AppResult<Reply> {
    let run = runs::get(&scope.pool, id).await.map_err(error)?;
    let open = runs::look(&scope.pool, &scope.config.workspaces, id).await;
    let url = scope.config.server.local_base_url();
    let work = brief(&open.map_err(error)?, &run, &url);
    Ok(ok(json!({"run": run, "work": work})))
}

#[derive(Deserialize)]
pub struct For {
    owner: Owner,
}

pub async fn next(
    scope: Scope,
    Path(id): Path<String>,
    Query(query): Query<For>,
) -> AppResult<Reply> {
    let workspaces = &scope.config.workspaces;
    let runs = runs::next(&scope.pool, workspaces, &id, query.owner).await;
    Ok(ok(json!({"next": runs.map_err(error)?})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Submit {
    token: Option<String>,
    report: Value,
}

pub async fn submit(
    scope: Scope,
    Author(actor): Author,
    Path(id): Path<Uuid>,
    body: Body<Submit>,
) -> AppResult<Reply> {
    let body = strict_body(body)?;
    let workspaces = &scope.config.workspaces;
    let token = body.token.as_deref();
    let sent = runs::submit(&scope.pool, workspaces, id, token, &body.report, &actor).await;
    let (accepted, _) = sent.map_err(error)?;
    let run = runs::get(&scope.pool, id).await.map_err(error)?;
    Ok(ok(json!({"accepted": accepted, "run": run})))
}

pub async fn evaluate(
    scope: Scope,
    Author(actor): Author,
    Path(id): Path<String>,
    body: Body<EvalInput>,
) -> AppResult<Reply> {
    let (pool, workspaces) = (&scope.pool, &scope.config.workspaces);
    let batch = evals::create(pool, workspaces, &id, strict_body(body)?, &actor).await;
    let batch = json!({"batch": batch.map_err(error)?});
    Ok((StatusCode::CREATED, Json(batch)))
}

pub async fn evaluated(scope: Scope, Path(id): Path<String>) -> AppResult<Reply> {
    let report = evals::report(&scope.pool, &id).await;
    Ok(ok(report.map_err(error)?))
}
