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
    let project = lock(&mut tx, project).await?;
    let saved = save_locked(
        &mut tx,
        project,
        (expected, dry_run),
        definition,
        actor,
        reason,
        false,
    )
    .await?;
    tx.commit().await?;
    Ok(saved)
}

pub async fn save_locked(
    tx: &mut PgConnection,
    mut project: Project,
    (expected, dry_run): (i64, bool),
    definition: &Value,
    actor: &str,
    reason: &str,
    reviewed: bool,
) -> Result<Saved> {
    project.edit_at(tx, true).await?;
    if expected != project.pipeline_revision {
        let current = get(tx, &project.id, project.pipeline_revision).await?;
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
        "SELECT count(*) FILTER (WHERE pipeline_revision_id IS NULL AND status <> 'cancelled'),
                count(*) FILTER (WHERE pipeline_revision_id IS NOT NULL AND status NOT IN ('done','cancelled'))
         FROM project_items WHERE project_id = $1 AND eval IS NULL",
    ).bind(&project.id).fetch_one(&mut *tx).await?;
    if !dry_run {
        let pending = sqlx::query_scalar::<_,bool>("SELECT EXISTS (
            SELECT 1 FROM project_events e WHERE project_id=$1 AND actor=$2 AND kind='rule_review'
                AND payload->'revision'=to_jsonb($3::bigint) AND NOT EXISTS (
                    SELECT 1 FROM project_events a WHERE a.project_id=e.project_id AND a.kind='rule_answer'
                    AND a.payload->>'review'=e.payload->>'review' AND a.payload->>'request' IS NULL))");
        if !reviewed
            && pending
                .bind(&project.id)
                .bind(actor)
                .bind(expected)
                .fetch_one(&mut *tx)
                .await?
        {
            return Err(conflict(
                "rule_approval_required",
                "검토 수정안은 사용자가 선택해야 합니다.",
            ));
        }
        project.pipeline_revision += 1;
        revise(tx, &project, definition, actor, reason).await?;
        write(tx, &project).await?;
        let saved = json!({"revision": project.pipeline_revision, "reason": reason});
        record(tx, project.at(), "pipeline_saved", actor, saved).await?;
    }
    Ok(Saved {
        dry_run,
        revision: project.pipeline_revision,
        new_definition_items,
        old_definition_items,
    })
}

pub async fn tighten(
    conn: &mut PgConnection,
    base: &Revision,
    path: &str,
    new: &Value,
) -> Result<Option<i64>> {
    let parts: Vec<_> = path.split('/').collect();
    let ["", "stages", index, "pass", gate, "value"] = parts[..] else {
        return Ok(None);
    };
    let stage = &base.definition["stages"][index.parse::<usize>().unwrap_or(usize::MAX)];
    let gate = &stage["pass"][gate.parse::<usize>().unwrap_or(usize::MAX)];
    let Some((old, new)) = gate["value"].as_f64().zip(new.as_f64()) else {
        return Ok(None);
    };
    let higher = gate["op"] == ">=" && new > old;
    if !higher && !(gate["op"] == "<=" && new < old) {
        return Ok(None);
    }
    let count:Option<i64>=sqlx::query_scalar(
        "WITH blocked AS (
            SELECT r.item_uid, r.input FROM stage_runs r JOIN project_items i ON i.uid=r.item_uid
            WHERE r.pipeline_revision_id=$1 AND r.stage_id=$2 AND r.kind='work' AND r.outcome='passed'
              AND i.eval IS NULL AND i.project_id=$3
              AND CASE WHEN jsonb_typeof(r.verdict->'report'->'measures'->$4::text)='number'
                  THEN CASE WHEN $5 THEN (r.verdict->'report'->'measures'->>$4::text)::float8 < $6
                       ELSE (r.verdict->'report'->'measures'->>$4::text)::float8 > $6 END ELSE true END)
         SELECT count(*) FROM blocked b
         HAVING count(*)>0 AND bool_and(EXISTS (
             SELECT 1 FROM stage_runs d JOIN decision_requests q ON d.id=q.stage_run_id
             JOIN decision_input_events e ON q.request_id=e.request_id AND e.kind='selection'
             JOIN project_pipeline_revisions v ON v.id=d.pipeline_revision_id
             JOIN jsonb_array_elements(v.definition->'stages') s ON s->>'id'=d.stage_id
             WHERE d.item_uid=b.item_uid AND v.id=$1 AND d.kind='work' AND d.outcome='failed'
                 AND s->>'judges'=$7 AND d.input->'refs'=b.input->'refs'))")
        .bind(base.id).bind(stage["id"].as_str()).bind(&base.project_id).bind(gate["measure"].as_str())
        .bind(higher).bind(new).bind(stage["judges"].as_str()).fetch_optional(conn).await?;
    Ok(count)
}
