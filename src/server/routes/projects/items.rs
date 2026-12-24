use axum::Json;
use axum::extract::Path;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Author, Body, Patch, Reason, Scope, error, explained, strict_body};
use crate::db::projects::control::{self, Action};
use crate::db::projects::items::{self, ItemInput};
use crate::db::projects::moving::{self, Move};
use crate::db::projects::runs::{self, Asked};
use crate::domain::pipeline::Run;
use crate::error::AppResult;

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectItemListResponse {
    items: Vec<runs::ItemView>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectItemResponse {
    item: runs::ItemView,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectItemMoveResponse {
    moved: moving::Moved,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectItemActionResponse {
    item: runs::ItemView,
    cancel: Vec<Uuid>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectRunResponse {
    run: Run,
}

type At = Path<(String, String)>;

pub async fn list(
    scope: Scope,
    Path(id): Path<String>,
) -> AppResult<Json<ProjectItemListResponse>> {
    let mut conn = scope.conn().await?;
    let views = runs::views(&mut conn, &id, None, &scope.config.workspaces).await;
    Ok(Json(ProjectItemListResponse {
        items: views.map_err(error)?,
    }))
}

async fn view(scope: &Scope, id: &str, item: &str) -> AppResult<runs::ItemView> {
    let mut conn = scope.conn().await?;
    let views = runs::views(&mut conn, id, Some(item), &scope.config.workspaces).await;
    Ok(views.map_err(error)?.remove(0))
}

pub async fn get(scope: Scope, Path((id, item)): At) -> AppResult<Json<ProjectItemResponse>> {
    Ok(Json(ProjectItemResponse {
        item: view(&scope, &id, &item).await?,
    }))
}

pub async fn create(
    scope: Scope,
    Author(actor): Author,
    Path(id): Path<String>,
    body: Body<ItemInput>,
) -> AppResult<(StatusCode, Json<ProjectItemResponse>)> {
    let item = items::create(&scope.pool, &id, strict_body(body)?, &actor).await;
    let view = view(&scope, &id, &item.map_err(error)?.id).await?;
    Ok((
        StatusCode::CREATED,
        Json(ProjectItemResponse { item: view }),
    ))
}

pub async fn patch(
    scope: Scope,
    Author(actor): Author,
    Path((id, item)): At,
    body: Body<Patch>,
) -> AppResult<Json<ProjectItemResponse>> {
    let body = strict_body(body)?;
    let expected = body.expected_revision;
    let workspaces = &scope.config.workspaces;
    let (at, fields) = ((&*id, &*item), body.fields);
    let patched = control::patch(&scope.pool, workspaces, at, expected, fields, &actor).await;
    patched.map_err(error)?;
    Ok(Json(ProjectItemResponse {
        item: view(&scope, &id, &item).await?,
    }))
}

pub async fn transfer(
    scope: Scope,
    Author(actor): Author,
    Path((id, item)): At,
    body: Body<Move>,
) -> AppResult<Json<ProjectItemMoveResponse>> {
    let body = strict_body(body)?;
    let workspaces = &scope.config.workspaces;
    let moved = moving::transfer(&scope.pool, workspaces, (&id, &item), &body, &actor).await;
    Ok(Json(ProjectItemMoveResponse {
        moved: moved.map_err(error)?,
    }))
}

pub async fn repin(
    scope: Scope,
    Author(actor): Author,
    Path((id, item)): At,
    body: Body<Reason>,
) -> AppResult<Json<ProjectItemActionResponse>> {
    let body = strict_body(body)?;
    let reason = explained(&body.reason)?;
    let workspaces = &scope.config.workspaces;
    let plan = control::repin(&scope.pool, workspaces, (&id, &item), None, &actor, reason).await;
    let plan = plan.map_err(error)?;
    let view = view(&scope, &id, &item).await?;
    Ok(Json(ProjectItemActionResponse {
        item: view,
        cancel: plan.cancel,
    }))
}

pub async fn act(
    scope: Scope,
    Author(actor): Author,
    Path((id, item)): At,
    body: Body<Action>,
) -> AppResult<Json<ProjectItemActionResponse>> {
    let action = strict_body(body)?;
    let workspaces = &scope.config.workspaces;
    let cancel = control::act(&scope.pool, workspaces, (&id, &item), &action, &actor).await;
    let cancel = cancel.map_err(error)?;
    let view = view(&scope, &id, &item).await?;
    Ok(Json(ProjectItemActionResponse { item: view, cancel }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    stage: String,
    #[serde(default)]
    key: String,
}

pub async fn start(
    scope: Scope,
    Author(actor): Author,
    Path((id, item)): At,
    body: Body<Start>,
) -> AppResult<Json<ProjectRunResponse>> {
    let at = strict_body(body)?;
    let uid = view(&scope, &id, &item).await?.item.uid;
    let (workspaces, at) = (&scope.config.workspaces, (&*at.stage, &*at.key));
    let run = runs::claim(&scope.pool, workspaces, uid, at, &actor).await;
    Ok(Json(ProjectRunResponse {
        run: run.map_err(error)?,
    }))
}

pub async fn ask(
    scope: Scope,
    Author(actor): Author,
    Path((id, item)): At,
    body: Body<Asked>,
) -> AppResult<Json<ProjectRunResponse>> {
    let asked = strict_body(body)?;
    let uid = view(&scope, &id, &item).await?.item.uid;
    let run = runs::ask(&scope.pool, &scope.config.workspaces, uid, asked, &actor).await;
    Ok(Json(ProjectRunResponse {
        run: run.map_err(error)?,
    }))
}
