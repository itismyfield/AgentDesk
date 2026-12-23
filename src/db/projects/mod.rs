pub mod artifacts;
pub mod control;
pub mod events;
pub mod items;
pub mod moving;
pub mod pipelines;
pub mod runs;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::config::WorkspaceConfig;
use crate::domain::pipeline::{Owner, Refusal};
use crate::error::{AppError, AppResult};
use events::{Place, record};

pub type Workspaces = BTreeMap<String, WorkspaceConfig>;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectStatus {
    #[default]
    Planned,
    Active,
    Archived,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Control {
    Running,
    Stopping,
    Stopped,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopMode {
    Immediate,
    Finish,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Project {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    pub repo: Option<String>,
    pub umbrella_issue: Option<i64>,
    pub status: ProjectStatus,
    pub control: Control,
    pub stop_mode: Option<StopMode>,
    pub control_epoch: i64,
    pub stage_owners: BTreeMap<String, Owner>,
    pub max_active_items: i32,
    pub decision_agent: Option<String>,
    pub paid_cap_usd: Option<f64>,
    pub pipeline_revision: i64,
    pub revision: i64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectInput {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    pub repo: Option<String>,
    pub umbrella_issue: Option<i64>,
    pub status: ProjectStatus,
    pub max_active_items: i32,
    pub decision_agent: Option<String>,
}

impl Default for ProjectInput {
    fn default() -> Self {
        Self {
            id: String::new(),
            workspace_id: String::new(),
            name: String::new(),
            repo: None,
            umbrella_issue: None,
            status: ProjectStatus::Planned,
            max_active_items: 2,
            decision_agent: None,
        }
    }
}

impl From<sqlx::Error> for AppError {
    fn from(error: sqlx::Error) -> Self {
        let broken = error.as_database_error();
        if let Some(broken) = broken.filter(|broken| broken.is_unique_violation()) {
            let index = broken.constraint().unwrap_or_default().to_owned();
            return conflict("already_exists", "같은 값이 이미 있습니다.")
                .with_context("index", index);
        }
        tracing::error!(%error, "project store failed");
        AppError::database("project store failed")
    }
}

impl From<Refusal> for AppError {
    fn from(refusal: Refusal) -> Self {
        invalid(refusal.code, refusal.detail)
    }
}

pub fn invalid(reason: &str, message: impl Into<String>) -> AppError {
    AppError::unprocessable(message).with_context("reason", reason)
}

pub fn conflict(reason: &str, message: impl Into<String>) -> AppError {
    AppError::conflict(message).with_context("reason", reason)
}

pub fn missing(what: &str, id: impl std::fmt::Display) -> AppError {
    AppError::not_found(format!("{what} {id} 없음"))
        .with_context("reason", format!("{what}_missing"))
}

fn named(id: &str) -> AppResult<()> {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_';
    if (1..=64).contains(&id.len()) && id.bytes().all(plain) {
        return Ok(());
    }
    Err(invalid("id_invalid", "ID는 영문 소문자, 숫자, -, _ 1~64자입니다.").with_context("id", id))
}

fn fresh(expected: i64, stored: i64) -> AppResult<()> {
    if expected == stored {
        return Ok(());
    }
    let changed = conflict(
        "revision_conflict",
        "그사이 바뀌었습니다. 다시 읽고 고치세요.",
    );
    Err(changed.with_context("revision", stored))
}

fn parsed<T: DeserializeOwned>(fields: Map<String, Value>) -> AppResult<T> {
    let parsed = serde_json::from_value(Value::Object(fields));
    parsed.map_err(|error| invalid("invalid_body", error.to_string()))
}

fn fields(source: &impl Serialize) -> Map<String, Value> {
    match json!(source) {
        Value::Object(fields) => fields,
        _ => Map::new(),
    }
}

fn overlaid<I, T>(row: &impl Serialize, patch: Map<String, Value>) -> AppResult<(I, T)>
where
    I: Default + DeserializeOwned + Serialize,
    T: DeserializeOwned,
{
    let editable = fields(&I::default());
    let mut row = fields(row);
    let mut input = row.clone();
    input.retain(|field, _| editable.contains_key(field));
    input.extend(patch);
    let input: I = parsed(input)?;
    row.extend(fields(&input));
    Ok((input, parsed(row)?))
}

impl Project {
    pub fn editable(&self) -> AppResult<()> {
        if self.control == Control::Stopping {
            return Err(conflict(
                "project_stopping",
                "멈추는 중입니다. 멈춘 뒤에 고치세요.",
            ));
        }
        Ok(())
    }

    fn at(&self) -> Place<'_> {
        Place {
            project: &self.id,
            item: None,
            run: None,
        }
    }
}

async fn one<T>(conn: &mut PgConnection, sql: &'static str, id: &str) -> AppResult<Option<T>>
where
    T: DeserializeOwned + Send + Unpin + 'static,
{
    let row: Option<Json<T>> = sqlx::query_scalar(sql)
        .bind(id)
        .fetch_optional(conn)
        .await?;
    Ok(row.map(|row| row.0))
}

pub async fn find(conn: &mut PgConnection, id: &str) -> AppResult<Project> {
    let found = one(conn, "SELECT to_jsonb(p) FROM projects p WHERE id = $1", id).await?;
    found.ok_or_else(|| missing("project", id))
}

pub async fn list(pool: &PgPool) -> AppResult<Vec<Project>> {
    let rows = sqlx::query_scalar("SELECT to_jsonb(p) FROM projects p ORDER BY id");
    let rows: Vec<Json<Project>> = rows.fetch_all(pool).await?;
    Ok(rows.into_iter().map(|row| row.0).collect())
}

pub(super) async fn share(conn: &mut PgConnection, id: &str) -> AppResult<Project> {
    let sql = "SELECT to_jsonb(p) FROM projects p WHERE id = $1 FOR SHARE";
    let found = one(conn, sql, id).await?;
    found.ok_or_else(|| missing("project", id))
}

pub(super) async fn lock(conn: &mut PgConnection, id: &str) -> AppResult<Project> {
    let sql = "SELECT to_jsonb(p) FROM projects p WHERE id = $1 FOR UPDATE";
    let found = one(conn, sql, id).await?;
    found.ok_or_else(|| missing("project", id))
}

async fn write(conn: &mut PgConnection, project: &Project) -> AppResult<()> {
    sqlx::query(
        "UPDATE projects p
         SET (name, repo, umbrella_issue, status, control, stop_mode, control_epoch, stage_owners,
              max_active_items, decision_agent, paid_cap_usd, pipeline_revision, revision) =
             (n.name, n.repo, n.umbrella_issue, n.status, n.control, n.stop_mode, n.control_epoch,
              n.stage_owners, n.max_active_items, n.decision_agent, n.paid_cap_usd,
              n.pipeline_revision, n.revision)
         FROM jsonb_populate_record(NULL::projects, $1) n WHERE p.id = n.id",
    )
    .bind(Json(project))
    .execute(conn)
    .await?;
    Ok(())
}

async fn revise(
    conn: &mut PgConnection,
    project: &Project,
    definition: &Value,
    actor: &str,
    reason: &str,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO project_pipeline_revisions (id, project_id, revision, definition, actor, reason)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(Uuid::new_v4())
    .bind(&project.id)
    .bind(project.pipeline_revision)
    .bind(definition)
    .bind(actor)
    .bind(reason)
    .execute(conn)
    .await?;
    Ok(())
}

fn valid(input: &ProjectInput) -> AppResult<()> {
    named(&input.id)?;
    if input.name.trim().is_empty() || !(1..=100).contains(&input.max_active_items) {
        let rule = "이름이 있어야 하고 max_active_items는 1~100입니다.";
        return Err(invalid("project_invalid", rule));
    }
    Ok(())
}

pub async fn create(
    pool: &PgPool,
    input: &ProjectInput,
    definition: &Value,
    actor: &str,
) -> AppResult<Project> {
    valid(input)?;
    let project = Project {
        id: input.id.clone(),
        workspace_id: input.workspace_id.clone(),
        name: input.name.clone(),
        repo: input.repo.clone(),
        umbrella_issue: input.umbrella_issue,
        status: input.status,
        control: Control::Running,
        stop_mode: None,
        control_epoch: 1,
        stage_owners: BTreeMap::new(),
        max_active_items: input.max_active_items,
        decision_agent: input.decision_agent.clone(),
        paid_cap_usd: None,
        pipeline_revision: 1,
        revision: 1,
    };
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO projects SELECT * FROM jsonb_populate_record(NULL::projects, $1)")
        .bind(Json(&project))
        .execute(&mut *tx)
        .await?;
    revise(&mut tx, &project, definition, actor, "create").await?;
    record(
        &mut tx,
        project.at(),
        "project_created",
        actor,
        json!(input),
    )
    .await?;
    tx.commit().await?;
    Ok(project)
}

pub async fn patch(
    pool: &PgPool,
    id: &str,
    expected: i64,
    patch: Map<String, Value>,
    actor: &str,
) -> AppResult<Project> {
    let mut tx = pool.begin().await?;
    let project = lock(&mut tx, id).await?;
    project.editable()?;
    fresh(expected, project.revision)?;
    let changes = json!(patch);
    let (input, mut next): (ProjectInput, Project) = overlaid(&project, patch)?;
    valid(&input)?;
    if (&next.id, &next.workspace_id) != (&project.id, &project.workspace_id) {
        let rule = "ID와 워크스페이스는 만든 뒤에 바꾸지 않습니다.";
        return Err(invalid("project_invalid", rule));
    }
    next.revision += 1;
    write(&mut tx, &next).await?;
    record(&mut tx, next.at(), "project_changed", actor, changes).await?;
    tx.commit().await?;
    Ok(next)
}
