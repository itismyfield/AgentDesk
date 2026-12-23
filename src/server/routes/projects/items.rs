use axum::Json;
use axum::extract::Path;
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::json;

use super::{Author, Body, Patch, Reason, Reply, Scope, explained, ok, strict_body};
use crate::db::projects::control::{self, Action};
use crate::db::projects::items::{self, ItemInput};
use crate::db::projects::moving::{self, Move};
use crate::db::projects::runs::{self, Asked};
use crate::error::AppResult;

type At = Path<(String, String)>;

pub async fn list(scope: Scope, Path(id): Path<String>) -> AppResult<Reply> {
    let mut conn = scope.pool.acquire().await?;
    let views = runs::views(&mut conn, &id, None, &scope.config.workspaces).await?;
    Ok(ok(json!({"items": views})))
}

async fn view(scope: &Scope, id: &str, item: &str) -> AppResult<runs::ItemView> {
    let mut conn = scope.pool.acquire().await?;
    let views = runs::views(&mut conn, id, Some(item), &scope.config.workspaces).await;
    views.map(|mut views| views.remove(0))
}

pub async fn get(scope: Scope, Path((id, item)): At) -> AppResult<Reply> {
    Ok(ok(json!({"item": view(&scope, &id, &item).await?})))
}

pub async fn create(
    scope: Scope,
    Author(actor): Author,
    Path(id): Path<String>,
    body: Body<ItemInput>,
) -> AppResult<Reply> {
    let item = items::create(&scope.pool, &id, strict_body(body)?, &actor).await?;
    let view = view(&scope, &id, &item.id).await?;
    Ok((StatusCode::CREATED, Json(json!({"item": view}))))
}

pub async fn patch(
    scope: Scope,
    Author(actor): Author,
    Path((id, item)): At,
    body: Body<Patch>,
) -> AppResult<Reply> {
    let body = strict_body(body)?;
    let expected = body.expected_revision;
    items::patch(&scope.pool, (&id, &item), expected, body.fields, &actor).await?;
    Ok(ok(json!({"item": view(&scope, &id, &item).await?})))
}

pub async fn transfer(
    scope: Scope,
    Author(actor): Author,
    Path((id, item)): At,
    body: Body<Move>,
) -> AppResult<Reply> {
    let body = strict_body(body)?;
    let workspaces = &scope.config.workspaces;
    let moved = moving::transfer(&scope.pool, workspaces, (&id, &item), &body, &actor).await?;
    Ok(ok(json!({"moved": moved})))
}

pub async fn repin(
    scope: Scope,
    Author(actor): Author,
    Path((id, item)): At,
    body: Body<Reason>,
) -> AppResult<Reply> {
    let body = strict_body(body)?;
    let reason = explained(&body.reason)?;
    let workspaces = &scope.config.workspaces;
    let plan = control::repin(&scope.pool, workspaces, (&id, &item), &actor, reason).await?;
    let view = view(&scope, &id, &item).await?;
    Ok(ok(json!({"item": view, "cancel": plan.cancel})))
}

pub async fn act(
    scope: Scope,
    Author(actor): Author,
    Path((id, item)): At,
    body: Body<Action>,
) -> AppResult<Reply> {
    let action = strict_body(body)?;
    let workspaces = &scope.config.workspaces;
    let cancel = control::act(&scope.pool, workspaces, (&id, &item), &action, &actor).await?;
    let view = view(&scope, &id, &item).await?;
    Ok(ok(json!({"item": view, "cancel": cancel})))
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
) -> AppResult<Reply> {
    let at = strict_body(body)?;
    let uid = view(&scope, &id, &item).await?.item.uid;
    let (workspaces, at) = (&scope.config.workspaces, (&*at.stage, &*at.key));
    let run = runs::claim(&scope.pool, workspaces, uid, at, &actor).await?;
    Ok(ok(json!({"run": run})))
}

pub async fn ask(
    scope: Scope,
    Author(actor): Author,
    Path((id, item)): At,
    body: Body<Asked>,
) -> AppResult<Reply> {
    let asked = strict_body(body)?;
    let uid = view(&scope, &id, &item).await?.item.uid;
    let run = runs::ask(&scope.pool, &scope.config.workspaces, uid, asked, &actor).await?;
    Ok(ok(json!({"run": run})))
}
