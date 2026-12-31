use axum::Json;
use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use super::{
    Asked as Queried, Author, Body, Patch, Reason, Scope, cursor_position, default_limit, error,
    explained, json_result, next_cursor, page_limit, revalidated, strict_body, strict_query,
};
use crate::db::projects::board::{self, ProjectItemCard, Sources};
use crate::db::projects::control;
use crate::db::projects::moving;
use crate::db::projects::runs::{self, Asked};
use crate::db::projects::{invalid, items};
use crate::domain::pipeline::{Action, Hold, ItemInput, ItemVersion, Move, Moved, Run};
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
    moved: Moved,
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
    let mut tx = scope.snapshot().await?;
    let (mut rows, sources) = board::item_page(
        &mut tx,
        &id,
        query.board_stage.as_deref(),
        query.waiting,
        before,
        query.limit + 1,
        scope.sync_minutes(),
    )
    .await
    .map_err(error)?;
    let next_cursor = next_cursor(&mut rows, limit, &within, |row| json!(row.0));
    let page = ProjectItemListResponse {
        items: rows.into_iter().map(|row| row.1).collect(),
        sources,
        next_cursor,
    };
    revalidated(&headers, page)
}

async fn read(scope: &Scope, conn: &mut PgConnection, id: &str, item: &str) -> AppResult<Value> {
    board::item_detail(conn, id, item, &scope.config.workspaces)
        .await
        .map_err(error)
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
    Author(actor, _): Author,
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

fn dependencies(agent: bool, input: &Value) -> AppResult<()> {
    let ids = input["depends_on"].as_array().filter(|_| agent);
    for id in ids.into_iter().flatten().filter_map(Value::as_str) {
        if input["required_results"][id]
            .as_str()
            .is_none_or(|s| s.trim().is_empty())
        {
            let why = format!("먼저 받아야 하는 결과를 required_results.{id}에 적으세요.");
            return Err(error(invalid("dependency_result_required", why)));
        }
    }
    Ok(())
}

pub async fn create(
    scope: Scope,
    Author(actor, agent): Author,
    Path(id): Path<String>,
    body: Body<ItemInput>,
) -> AppResult<(StatusCode, Json<ProjectItemResponse>)> {
    let input = strict_body(body)?;
    dependencies(agent, &json!(input))?;
    let item = items::create(&scope.pool, &id, input, &actor).await;
    let view = view(&scope, &id, &item.map_err(error)?.id).await?;
    Ok((
        StatusCode::CREATED,
        Json(ProjectItemResponse { item: view }),
    ))
}

pub async fn patch(
    scope: Scope,
    Author(actor, agent): Author,
    Path((id, item)): At,
    body: Body<Patch>,
) -> AppResult<Json<ProjectItemResponse>> {
    let body = strict_body(body)?;
    let expected = body.expected_revision;
    let workspaces = &scope.config.workspaces;
    let (at, fields) = ((&*id, &*item), body.fields);
    dependencies(agent, &json!(fields))?;
    let patched = control::patch(&scope.pool, workspaces, at, expected, fields, &actor).await;
    patched.map_err(error)?;
    Ok(Json(ProjectItemResponse {
        item: view(&scope, &id, &item).await?,
    }))
}

pub async fn transfer(
    scope: Scope,
    Author(actor, agent): Author,
    Path((id, item)): At,
    body: Body<Move>,
) -> AppResult<Json<ProjectItemMoveResponse>> {
    let body = strict_body(body)?;
    let workspaces = &scope.config.workspaces;
    dependencies(
        agent,
        &json!({"depends_on":body.depends_on, "required_results":body.required_results}),
    )?;
    let moved = moving::transfer(&scope.pool, workspaces, (&id, &item), &body, &actor).await;
    json_result(moved.map(|moved| ProjectItemMoveResponse { moved }))
}

pub async fn repin(
    scope: Scope,
    Author(actor, _): Author,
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
#[serde(untagged)]
pub enum ItemAction {
    Lane(LaneCommand),
    Standard {
        expected: Option<ItemVersion>,
        #[serde(flatten)]
        action: Action,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LaneCommand {
    run: Uuid,
    turn: String,
    seq: u64,
    lane: String,
    #[serde(default)]
    text: String,
}

impl LaneCommand {
    pub(super) fn apply(&self, run: &mut Run) -> Result<(), crate::db::projects::ProjectError> {
        let bad = || invalid("lane_conflict", "레인 실행, 턴 또는 지시 순번이 다릅니다.");
        if !run.open() || run.revoked_at.is_some() || run.id != self.run {
            return Err(bad());
        }
        let e = &mut run.evidence;
        if !e["lane_role"].is_string() || e["cancel"] == true || e["turn_id"] != self.turn {
            return Err(bad());
        }
        let last = e["lane_seq"].as_u64().unwrap_or(0);
        let paused = e["paused"] == true;
        if self.seq.checked_sub(1) != Some(last) || !e["lane_command"].is_null() {
            return Err(bad());
        }
        match self.lane.as_str() {
            "send" if !paused && !self.text.trim().is_empty() => (),
            "pause" if !paused => (),
            "resume" if paused => (),
            _ => return Err(bad()),
        }
        e["lane_command"] = json!(self);
        Ok(())
    }
}

pub async fn act(
    scope: Scope,
    Author(actor, _): Author,
    Path((id, item)): At,
    body: Body<ItemAction>,
) -> AppResult<Json<ProjectItemActionResponse>> {
    let workspaces = &scope.config.workspaces;
    let (expected, action) = match strict_body(body)? {
        ItemAction::Standard { expected, action } => (expected, action),
        ItemAction::Lane(cmd) => {
            let uid = runs::get(&scope.pool, cmd.run)
                .await
                .map_err(error)?
                .item_uid;
            runs::change(&scope.pool, workspaces, uid, false, &actor, |open| {
                let run = open
                    .case
                    .runs
                    .iter_mut()
                    .find(|r| r.id == cmd.run && open.item.id == item && open.project.id == id)
                    .ok_or_else(|| invalid("lane_conflict", "레인 일감이 다릅니다."))?;
                cmd.apply(run)
            })
            .await
            .map_err(error)?;
            let item = view(&scope, &id, &item).await?;
            return Ok(Json(ProjectItemActionResponse {
                item,
                cancel: vec![],
            }));
        }
    };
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

pub async fn ask(
    scope: Scope,
    Author(actor, _): Author,
    Path((id, item)): At,
    body: Body<Asked>,
) -> AppResult<Json<ProjectRunResponse>> {
    let asked = strict_body(body)?;
    let uid = uid(&scope, &id, &item).await?;
    let run = runs::ask(&scope.pool, &scope.config.workspaces, uid, asked, &actor).await;
    json_result(run.map(|run| ProjectRunResponse { run }))
}
