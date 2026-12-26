use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::error::{ProjectError, Result};
use super::events::record;
use super::{Project, conflict, invalid, lock, missing, revise, write};
use crate::domain::pipeline::{Definition, Problem};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "PipelineRevision"))]
pub struct Revision {
    pub id: Uuid,
    pub project_id: String,
    pub revision: i64,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    #[cfg_attr(feature = "dashboard-ts", ts(as = "Option<Value>", optional))]
    pub definition: Value,
    pub actor: String,
    pub reason: String,
    pub created_at: DateTime<Utc>,
}

pub fn refused(problems: Vec<Problem>) -> ProjectError {
    let refused = invalid("pipeline_invalid", "정의에 고칠 곳이 있습니다.");
    refused.with_context("problems", problems)
}

pub fn parse(source: &Value) -> Result<Definition> {
    Definition::parse(source).map_err(refused)
}

pub async fn get(conn: &mut PgConnection, project: &str, revision: i64) -> Result<Revision> {
    let row: Option<Json<Revision>> = sqlx::query_scalar(
        "SELECT to_jsonb(r) FROM project_pipeline_revisions r
         WHERE project_id = $1 AND revision = $2",
    )
    .bind(project)
    .bind(revision)
    .fetch_optional(conn)
    .await?;
    row.map(|row| row.0)
        .ok_or_else(|| missing("revision", revision))
}

pub(super) async fn current(conn: &mut PgConnection, project: &Project) -> Result<Definition> {
    let row = get(conn, &project.id, project.pipeline_revision).await?;
    parse(&row.definition)
}

pub async fn history(pool: &PgPool, project: &str) -> Result<Vec<Revision>> {
    let rows: Vec<Json<Revision>> = sqlx::query_scalar(
        "SELECT to_jsonb(r) - 'definition' FROM project_pipeline_revisions r
         WHERE project_id = $1 ORDER BY revision DESC",
    )
    .bind(project)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|row| row.0).collect())
}

#[derive(Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "PipelineSaveResponse"))]
pub struct Saved {
    dry_run: bool,
    revision: i64,
    new_definition_items: i64,
    old_definition_items: i64,
}

pub async fn save(
    pool: &PgPool,
    project: &str,
    (expected, dry_run): (i64, bool),
    definition: &Value,
    actor: &str,
    reason: &str,
) -> Result<Saved> {
    let mut tx = pool.begin().await?;
    let mut project = lock(&mut tx, project).await?;
    project.edit_at(&mut tx, true).await?;
    if expected != project.pipeline_revision {
        let current = get(&mut tx, &project.id, project.pipeline_revision).await?;
        let changed = conflict(
            "pipeline_revision_conflict",
            "정의가 그사이 바뀌었습니다. 다시 읽고 고치세요.",
        );
        return Err(changed
            .with_context("expected_revision", expected)
            .with_context("current_revision", current.revision)
            .with_context("current_actor", current.actor));
    }
    let (new_definition_items, old_definition_items): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE pipeline_revision_id IS NULL AND status NOT IN ('done','cancelled')),
                count(*) FILTER (WHERE pipeline_revision_id IS NOT NULL AND status NOT IN ('done','cancelled'))
         FROM project_items WHERE project_id = $1 AND eval IS NULL",
    ).bind(&project.id).fetch_one(&mut *tx).await?;
    if !dry_run {
        project.pipeline_revision += 1;
        revise(&mut tx, &project, definition, actor, reason).await?;
        write(&mut tx, &project).await?;
        let saved = json!({"revision": project.pipeline_revision, "reason": reason});
        record(&mut tx, project.at(), "pipeline_saved", actor, saved).await?;
    }
    tx.commit().await?;
    Ok(Saved {
        dry_run,
        revision: project.pipeline_revision,
        new_definition_items,
        old_definition_items,
    })
}
