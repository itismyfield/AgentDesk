use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::events::{Place, record};
use super::{
    Project, Workspaces, conflict, find, fresh, invalid, lock, missing, named, overlaid, pipelines,
    runs,
};
use crate::domain::pipeline::{Criterion, Executor, ItemStatus, Spec};
use crate::error::{AppError, AppResult};
use crate::utils::dag::{self, DagError};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Priority {
    #[serde(rename = "0")]
    Now,
    #[serde(rename = "0'")]
    Next,
    #[serde(rename = "1")]
    Normal,
    #[serde(rename = "2")]
    Later,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Item {
    pub uid: Uuid,
    pub project_id: String,
    pub id: String,
    pub title: String,
    #[serde(flatten)]
    pub spec: Spec,
    pub repo: Option<String>,
    pub issue_number: Option<i64>,
    pub closes_issue: bool,
    pub priority: Option<Priority>,
    pub roi: Option<i16>,
    pub level: Option<String>,
    pub status: ItemStatus,
    pub status_reason: Option<Value>,
    pub pipeline_revision_id: Option<Uuid>,
    pub pinned_spec: Option<Spec>,
    pub cap_usd: Option<f64>,
    pub pending_parent: Option<Value>,
    pub eval: Option<Value>,
    pub released_at: Option<DateTime<Utc>>,
    pub revision: i64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ItemInput {
    pub id: String,
    pub title: String,
    pub body: String,
    pub acceptance: Vec<Criterion>,
    pub input: Map<String, Value>,
    pub skip: Vec<String>,
    pub repo: Option<String>,
    pub issue_number: Option<i64>,
    pub closes_issue: bool,
    pub priority: Option<Priority>,
    pub roi: Option<i16>,
    pub level: Option<String>,
    pub depends_on: Vec<String>,
}

impl Item {
    pub fn at(&self) -> Place<'_> {
        Place {
            project: &self.project_id,
            item: Some(self.uid),
            run: None,
        }
    }
}

pub(super) async fn insert(conn: &mut PgConnection, item: &Item) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO project_items SELECT * FROM jsonb_populate_record(NULL::project_items, $1)",
    )
    .bind(Json(item))
    .execute(conn)
    .await?;
    Ok(())
}

pub(super) async fn write(conn: &mut PgConnection, item: &Item) -> AppResult<()> {
    sqlx::query(
        "UPDATE project_items i
         SET (project_id, title, body, acceptance, input, skip, repo, issue_number, closes_issue,
              priority, roi, level, status, status_reason, pipeline_revision_id, pinned_spec,
              cap_usd, pending_parent, released_at, revision) =
             (n.project_id, n.title, n.body, n.acceptance, n.input, n.skip, n.repo, n.issue_number,
              n.closes_issue, n.priority, n.roi, n.level, n.status, n.status_reason,
              n.pipeline_revision_id, n.pinned_spec, n.cap_usd, n.pending_parent, n.released_at,
              n.revision)
         FROM jsonb_populate_record(NULL::project_items, $1) n WHERE i.uid = n.uid",
    )
    .bind(Json(item))
    .execute(conn)
    .await?;
    Ok(())
}

pub(super) async fn uid(conn: &mut PgConnection, project: &str, id: &str) -> AppResult<Uuid> {
    let uid = sqlx::query_scalar("SELECT uid FROM project_items WHERE project_id = $1 AND id = $2");
    let uid = uid.bind(project).bind(id).fetch_optional(conn).await?;
    uid.ok_or_else(|| missing("item", id))
}

pub(super) async fn locked(
    conn: &mut PgConnection,
    project: &str,
    uids: &[Uuid],
) -> AppResult<Vec<Item>> {
    let rows: Vec<Json<Item>> = sqlx::query_scalar(
        "SELECT to_jsonb(i) FROM project_items i
         WHERE project_id = $1 AND uid = ANY($2) ORDER BY uid FOR UPDATE",
    )
    .bind(project)
    .bind(uids)
    .fetch_all(conn)
    .await?;
    if rows.len() < uids.len() {
        let moved = "일감이 다른 프로젝트로 옮겨졌습니다. 다시 읽으세요.";
        return Err(conflict("item_moved", moved));
    }
    Ok(rows.into_iter().map(|row| row.0).collect())
}

pub(super) async fn edges(
    conn: &mut PgConnection,
    project: &str,
) -> AppResult<HashMap<String, Vec<String>>> {
    let rows: Vec<(String, Vec<String>)> = sqlx::query_as(
        "SELECT i.id, COALESCE(array_agg(d.id ORDER BY d.id) FILTER (WHERE d.id IS NOT NULL), '{}')
         FROM project_items i LEFT JOIN project_item_deps e ON e.item_uid = i.uid
         LEFT JOIN project_items d ON d.uid = e.depends_on_uid
         WHERE i.project_id = $1 GROUP BY i.id",
    )
    .bind(project)
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().collect())
}

pub(super) fn acyclic(edges: &HashMap<String, Vec<String>>) -> AppResult<()> {
    let ids = edges.keys().enumerate();
    let ids = ids.map(|(index, id)| (&**id, index)).collect();
    let nodes = edges.iter().map(|(id, needs)| (&**id, &**needs));
    dag::validate_dependencies(&ids, nodes).map_err(|error| match error {
        DagError::Cycle(path) => {
            let refused = invalid("dependency_cycle", "선행이 서로를 기다립니다.");
            refused.with_context("path", path)
        }
        DagError::MissingDependency { dependency, .. } => unknown(&dependency),
        DagError::RepeatedDependency { dependency, .. } | DagError::DuplicateNode(dependency) => {
            let refused = invalid("dependency_repeated", "같은 선행을 두 번 적었습니다.");
            refused.with_context("dependency", dependency)
        }
    })
}

fn unknown(dependency: &str) -> AppError {
    let refused = invalid("dependency_not_found", "선행으로 적은 일감이 없습니다.");
    refused.with_context("dependency", dependency)
}

async fn elsewhere(
    conn: &mut PgConnection,
    item: &Item,
    stored: bool,
    dependency: &str,
) -> AppResult<AppError> {
    let found: Option<(String, String)> = sqlx::query_as(
        "SELECT project_id, title FROM project_items WHERE id = $1 ORDER BY project_id LIMIT 1",
    )
    .bind(dependency)
    .fetch_optional(conn)
    .await?;
    let Some((project, title)) = found else {
        return Ok(unknown(dependency));
    };
    let (from, id) = (&item.project_id, &item.id);
    let (hint, request) = match stored {
        true => (
            "move",
            json!({
                "method": "POST", "path": format!("/api/projects/{from}/items/{id}/move"),
                "body": {"to_project": project, "with": [], "dry_run": true},
            }),
        ),
        false => (
            "create",
            json!({"method": "POST", "path": format!("/api/projects/{project}/items")}),
        ),
    };
    let message =
        "다른 일감의 결과가 필요하면 같은 프로젝트에 둡니다. 아래 요청으로 먼저 옮기세요.";
    let refused = invalid("dependency_in_other_project", message)
        .with_context("item", id)
        .with_context(
            "dependency",
            json!({"project_id": project, "item_id": dependency, "title": title}),
        );
    Ok(refused.with_context(hint, request))
}

pub(super) async fn depend(
    conn: &mut PgConnection,
    item: &Item,
    stored: bool,
    needs: &[String],
) -> AppResult<()> {
    let mut graph = edges(conn, &item.project_id).await?;
    if let Some(other) = needs.iter().find(|need| !graph.contains_key(*need)) {
        return Err(elsewhere(conn, item, stored, other).await?);
    }
    graph.insert(item.id.clone(), needs.to_vec());
    acyclic(&graph)?;
    sqlx::query("DELETE FROM project_item_deps WHERE item_uid = $1")
        .bind(item.uid)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "INSERT INTO project_item_deps (project_id, item_uid, depends_on_uid)
         SELECT project_id, $2, uid FROM project_items WHERE project_id = $1 AND id = ANY($3)",
    )
    .bind(&item.project_id)
    .bind(item.uid)
    .bind(needs)
    .execute(conn)
    .await?;
    Ok(())
}

pub(super) async fn refresh(conn: &mut PgConnection, uids: &[Uuid], actor: &str) -> AppResult<()> {
    sqlx::query("SELECT 1 FROM project_items WHERE uid = ANY($1) ORDER BY uid FOR UPDATE")
        .bind(uids)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "WITH judged AS (
             SELECT i.uid,
                 CASE WHEN jsonb_array_length(i.acceptance) = 0 OR i.priority IS NULL THEN 'draft'
                      WHEN b.ids IS NOT NULL THEN 'waiting' ELSE 'ready' END AS status,
                 CASE WHEN b.ids IS NOT NULL
                      THEN jsonb_build_object('blocked_by', b.ids) END AS reason
             FROM project_items i CROSS JOIN LATERAL (
                 SELECT jsonb_agg(d.id ORDER BY d.id) AS ids
                 FROM project_item_deps e JOIN project_items d ON d.uid = e.depends_on_uid
                 WHERE e.item_uid = i.uid AND d.released_at IS NULL) b
             WHERE i.uid = ANY($1)),
         changed AS (
             UPDATE project_items i SET status = j.status, status_reason = j.reason
             FROM judged j
             WHERE i.uid = j.uid AND i.status IN ('draft', 'waiting', 'ready')
               AND (i.status, i.status_reason) IS DISTINCT FROM (j.status, j.reason)
             RETURNING i.project_id, i.uid, i.status, i.status_reason)
         INSERT INTO project_events (project_id, item_uid, kind, actor, payload)
         SELECT project_id, uid, 'item_status', $2,
                jsonb_build_object('status', status, 'reason', status_reason)
         FROM changed",
    )
    .bind(uids)
    .bind(actor)
    .execute(conn)
    .await?;
    Ok(())
}

pub(super) async fn followers(conn: &mut PgConnection, uid: Uuid) -> AppResult<Vec<Uuid>> {
    let rows =
        sqlx::query_scalar("SELECT item_uid FROM project_item_deps WHERE depends_on_uid = $1");
    Ok(rows.bind(uid).fetch_all(conn).await?)
}

async fn valid(conn: &mut PgConnection, project: &Project, input: &ItemInput) -> AppResult<()> {
    named(&input.id)?;
    if input.title.trim().is_empty() {
        return Err(invalid("item_invalid", "제목이 있어야 합니다."));
    }
    let mut ids: Vec<_> = input.acceptance.iter().map(|rule| &rule.id).collect();
    ids.sort();
    if ids.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(invalid("item_invalid", "완료 기준의 ID가 겹칩니다."));
    }
    if input.closes_issue && (input.repo.is_none() || input.issue_number.is_none()) {
        return Err(invalid(
            "item_invalid",
            "닫을 이슈의 저장소와 번호가 있어야 합니다.",
        ));
    }
    if input.skip.is_empty() {
        return Ok(());
    }
    let current = pipelines::current(conn, project).await?;
    let optional = |id: &&String| !current.stage(id).is_some_and(|stage| stage.optional());
    match input.skip.iter().find(optional) {
        Some(stage) => Err(invalid("stage_not_optional", stage)),
        None => Ok(()),
    }
}

pub async fn create(
    pool: &PgPool,
    project: &str,
    input: ItemInput,
    actor: &str,
) -> AppResult<Item> {
    let mut tx = pool.begin().await?;
    let project = lock(&mut tx, project).await?;
    project.editable()?;
    valid(&mut tx, &project, &input).await?;
    let written = json!(input);
    let item = Item {
        uid: Uuid::new_v4(),
        project_id: project.id,
        id: input.id,
        title: input.title,
        spec: Spec {
            body: input.body,
            acceptance: input.acceptance,
            input: Value::Object(input.input),
            skip: input.skip,
        },
        repo: input.repo.or(project.repo),
        issue_number: input.issue_number,
        closes_issue: input.closes_issue,
        priority: input.priority,
        roi: input.roi,
        level: input.level,
        revision: 1,
        ..Item::default()
    };
    insert(&mut tx, &item).await?;
    depend(&mut tx, &item, false, &input.depends_on).await?;
    record(&mut tx, item.at(), "item_created", actor, written).await?;
    refresh(&mut tx, &[item.uid], actor).await?;
    let mut items = locked(&mut tx, &item.project_id, &[item.uid]).await?;
    tx.commit().await?;
    Ok(items.remove(0))
}

pub async fn patch(
    pool: &PgPool,
    workspaces: &Workspaces,
    (project, id): (&str, &str),
    expected: i64,
    patch: Map<String, Value>,
    actor: &str,
) -> AppResult<Item> {
    let mut tx = pool.begin().await?;
    let project = lock(&mut tx, project).await?;
    project.editable()?;
    let uid = uid(&mut tx, &project.id, id).await?;
    let item = locked(&mut tx, &project.id, &[uid]).await?.remove(0);
    fresh(expected, item.revision)?;
    let changes = json!({"changes": patch, "pinned": item.pinned_spec.is_some()});
    let rewired = patch.contains_key("depends_on");
    let (input, mut next): (ItemInput, Item) = overlaid(&item, patch)?;
    valid(&mut tx, &project, &input).await?;
    if input.id != item.id {
        return Err(invalid("item_invalid", "ID는 만든 뒤에 바꾸지 않습니다."));
    }
    if rewired {
        depend(&mut tx, &item, true, &input.depends_on).await?;
    }
    next.revision += 1;
    write(&mut tx, &next).await?;
    record(&mut tx, item.at(), "item_changed", actor, changes).await?;
    refresh(&mut tx, &[uid], actor).await?;
    if rewired {
        let mut open = runs::open(&mut tx, uid, true, workspaces).await?;
        open.case.release(|run| run.executor == Executor::Decision);
        open.save(&mut tx, actor).await?;
    }
    let next = locked(&mut tx, &project.id, &[uid]).await?.remove(0);
    tx.commit().await?;
    Ok(next)
}

pub async fn all(conn: &mut PgConnection, project: &str, id: Option<&str>) -> AppResult<Vec<Item>> {
    find(conn, project).await?;
    let rows: Vec<Json<Item>> = sqlx::query_scalar(
        "SELECT to_jsonb(i) FROM project_items i
         WHERE project_id = $1 AND ($2::TEXT IS NULL OR id = $2)
         ORDER BY priority NULLS LAST, roi DESC NULLS LAST, id",
    )
    .bind(project)
    .bind(id)
    .fetch_all(conn)
    .await?;
    match id.filter(|_| rows.is_empty()) {
        Some(id) => Err(missing("item", id)),
        None => Ok(rows.into_iter().map(|row| row.0).collect()),
    }
}
