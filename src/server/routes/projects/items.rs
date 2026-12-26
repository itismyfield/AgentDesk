use axum::Json;
use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use super::{
    Asked as Queried, Author, Body, Patch, Reason, Scope, cursor_position, database_unavailable,
    default_limit, error, explained, json_result, next_cursor, page_limit, revalidated,
    strict_body, strict_query,
};
use crate::db::projects::board::{self, ItemFilter, ProjectItemCard, Sources};
use crate::db::projects::control::{self, Action};
use crate::db::projects::items::{self, ItemInput};
use crate::db::projects::missing;
use crate::db::projects::moving::{self, Move};
use crate::db::projects::runs::{self, Asked};
use crate::db::projects::waiting::Hold;
use crate::domain::pipeline::Run;
use crate::error::AppResult;

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectItemListResponse {
    items: Vec<ProjectItemCard>,
    sources: Sources,
    next_cursor: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectItemResponse {
    #[cfg_attr(test, ts(type = "ProjectItem & ProjectItemCard"))]
    item: Value,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectItemMoveResponse {
    moved: moving::Moved,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectItemActionResponse {
    #[cfg_attr(test, ts(type = "ProjectItem & ProjectItemCard"))]
    item: Value,
    cancel: Vec<Uuid>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ProjectRunResponse {
    run: Run,
}

type At = Path<(String, String)>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wanted {
    board_stage: Option<String>,
    #[serde(default)]
    waiting: bool,
    #[serde(default = "default_limit")]
    limit: i64,
    cursor: Option<String>,
}

pub async fn list(
    scope: Scope,
    headers: HeaderMap,
    Path(id): Path<String>,
    query: Queried<Wanted>,
) -> AppResult<Response> {
    let query = strict_query(query)?;
    let limit = page_limit(query.limit)?;
    let within = json!([id, query.board_stage, query.waiting]);
    let before = cursor_position(&within, query.cursor.as_deref())?;
    let by = ItemFilter {
        id: None,
        board_stage: query.board_stage.as_deref(),
        waiting: query.waiting,
    };
    let mut tx = scope.snapshot().await?;
    let sources = board::sources(&mut tx, &id, scope.sync_minutes()).await;
    let sources = sources.map_err(database_unavailable)?;
    let sources = sources.ok_or_else(|| error(missing("project", &id)))?;
    let page = board::items(
        &mut tx,
        &id,
        &scope.config.workspaces,
        by,
        before,
        query.limit + 1,
    )
    .await;
    let mut rows = page.map_err(database_unavailable)?;
    let next_cursor = next_cursor(&mut rows, limit, &within, |row| json!(row.0));
    let page = ProjectItemListResponse {
        items: rows.into_iter().map(|row| row.1).collect(),
        sources,
        next_cursor,
    };
    revalidated(&headers, page)
}

async fn read(scope: &Scope, conn: &mut PgConnection, id: &str, item: &str) -> AppResult<Value> {
    let views = runs::views(conn, id, Some(item), &scope.config.workspaces).await;
    let mut view = json!(views.map_err(error)?.remove(0));
    let by = ItemFilter {
        id: Some(item),
        ..ItemFilter::default()
    };
    let cards = board::items(conn, id, &scope.config.workspaces, by, None, 1).await;
    let card = cards.map_err(database_unavailable)?.pop();
    let (_, card) = card.ok_or_else(|| error(missing("item", item)))?;
    if let (Value::Object(view), Value::Object(card)) = (&mut view, json!(card)) {
        view.extend(card);
    }
    Ok(view)
}

async fn view(scope: &Scope, id: &str, item: &str) -> AppResult<Value> {
    read(scope, &mut *scope.conn().await?, id, item).await
}

async fn uid(scope: &Scope, id: &str, item: &str) -> AppResult<Uuid> {
    let found = items::uid(&mut *scope.conn().await?, id, item).await;
    found.map_err(error)
}

pub async fn get(scope: Scope, headers: HeaderMap, Path((id, item)): At) -> AppResult<Response> {
    let mut tx = scope.snapshot().await?;
    let item = read(&scope, &mut tx, &id, &item).await?;
    revalidated(&headers, ProjectItemResponse { item })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Held {
    expected_item_revision: i64,
    #[serde(deserialize_with = "Option::deserialize")]
    waiting: Option<Hold>,
}

pub async fn hold(
    scope: Scope,
    Author(actor): Author,
    Path((id, item)): At,
    body: Body<Held>,
) -> AppResult<Json<ProjectItemResponse>> {
    let body = strict_body(body)?;
    let (at, expected) = ((&*id, &*item), body.expected_item_revision);
    let workspaces = &scope.config.workspaces;
    let held = control::hold(&scope.pool, workspaces, at, expected, body.waiting, &actor).await;
    held.map_err(error)?;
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
    json_result(moved.map(|moved| ProjectItemMoveResponse { moved }))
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

#[derive(Deserialize)]
pub struct ItemAction {
    expected: Option<control::ItemVersion>,
    #[serde(flatten)]
    action: Action,
}

pub async fn act(
    scope: Scope,
    Author(actor): Author,
    Path((id, item)): At,
    body: Body<ItemAction>,
) -> AppResult<Json<ProjectItemActionResponse>> {
    let ItemAction { expected, action } = strict_body(body)?;
    let workspaces = &scope.config.workspaces;
    let cancel = control::act_at(
        &scope.pool,
        workspaces,
        (&id, &item),
        &action,
        &actor,
        expected,
    )
    .await;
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
    let uid = uid(&scope, &id, &item).await?;
    let (workspaces, at) = (&scope.config.workspaces, (&*at.stage, &*at.key));
    let run = runs::claim(&scope.pool, workspaces, uid, at, &actor).await;
    json_result(run.map(|run| ProjectRunResponse { run }))
}

pub async fn ask(
    scope: Scope,
    Author(actor): Author,
    Path((id, item)): At,
    body: Body<Asked>,
) -> AppResult<Json<ProjectRunResponse>> {
    let asked = strict_body(body)?;
    let uid = uid(&scope, &id, &item).await?;
    let run = runs::ask(&scope.pool, &scope.config.workspaces, uid, asked, &actor).await;
    json_result(run.map(|run| ProjectRunResponse { run }))
}
