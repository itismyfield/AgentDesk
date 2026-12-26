use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::error::{ProjectError, Result};
use super::events::{pending_rules, record};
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
        "SELECT (to_jsonb(r) - 'definition') || jsonb_build_object('reason',
             concat_ws(E'\n', r.reason, (SELECT string_agg(payload->>'reason', E'\n' ORDER BY seq)
                 FROM project_events WHERE project_id=$1 AND kind='rule_declined'
                 AND payload->'revision'=to_jsonb(r.revision))))
         FROM project_pipeline_revisions r WHERE project_id = $1 ORDER BY revision DESC",
    )
    .bind(project)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|row| row.0).collect())
}

pub async fn candidates(pool: &PgPool, project: &str) -> Result<Vec<Value>> {
    let saved = sqlx::query_scalar(
        "SELECT DISTINCT jsonb_path_query(definition, '$.roles.*[*]') - 'level' - 'rework'
         FROM project_pipeline_revisions WHERE project_id = $1",
    );
    Ok(saved.bind(project).fetch_all(pool).await?)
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
    wanted: (i64, bool),
    source: &Value,
    actor: &str,
    why: &str,
) -> Result<Saved> {
    let mut tx = pool.begin().await?;
    let mut p = lock(&mut tx, project).await?;
    let saved = save_locked(&mut tx, &mut p, wanted, source, actor, why, false).await?;
    tx.commit().await?;
    Ok(saved)
}

pub async fn save_locked(
    tx: &mut PgConnection,
    project: &mut Project,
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
        "SELECT count(*) FILTER (WHERE pipeline_revision_id IS NULL AND status NOT IN ('done','cancelled')),
                count(*) FILTER (WHERE pipeline_revision_id IS NOT NULL AND status NOT IN ('done','cancelled'))
         FROM project_items WHERE project_id = $1 AND eval IS NULL",
    ).bind(&project.id).fetch_one(&mut *tx).await?;
    if !dry_run {
        let id = &project.id;
        let blocks = |r: &Value| r["actor"] == actor && r["revision"] == expected;
        if !reviewed && pending_rules(tx, id, true).await?.iter().any(blocks) {
            let rule = "검토 수정안은 사용자가 선택해야 합니다.";
            return Err(conflict("rule_approval_required", rule));
        }
        project.pipeline_revision += 1;
        revise(tx, project, definition, actor, reason).await?;
        write(tx, project).await?;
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

pub(super) const PASSED: &str = "WITH passed AS (
    SELECT r.*, EXISTS (
        SELECT 1 FROM stage_runs d JOIN decision_requests q ON q.stage_run_id=d.id
        JOIN decision_input_events e ON e.request_id=q.request_id AND e.kind='selection'
        JOIN jsonb_array_elements($1::jsonb->'stages') s ON s->>'id'=d.stage_id
        WHERE d.item_uid=r.item_uid AND d.pipeline_revision_id=$3 AND d.kind='work'
          AND s->>'judges'=original->>'judges' AND d.outcome IN ('passed','failed')
          AND d.input->'refs'=r.input->'refs' HAVING bool_and(d.outcome='failed')) AS bad
    FROM stage_runs r JOIN project_items i ON i.uid=r.item_uid
    JOIN jsonb_array_elements($1::jsonb->'stages') original ON original->>'id'=r.stage_id
    WHERE original ? 'judges' AND r.pipeline_revision_id=$3 AND r.kind='work' AND r.outcome='passed'
      AND i.eval IS NULL AND i.project_id=$4)";

type Edit = (Value, Value, Option<Vec<i64>>);
pub async fn proposals(db: &mut PgConnection, base: &Revision, edits: &Value) -> Result<Vec<Edit>> {
    let sql = format!("{PASSED}, changes AS (
            SELECT edit, pos, path, $1::jsonb #> path AS before, edit->'value' AS val,
                edit->>'path' ~ '^/stages/[0-9]+/run/brief$' AND $1 #> path[1:2] -> 'run' ? 'agent' AS brief,
                $1 #> path[1:2] AS stage, $1 #> path[1:4] AS gate
            FROM jsonb_array_elements(CASE WHEN jsonb_typeof($2::jsonb)='array' THEN $2 ELSE '[]' END) WITH ORDINALITY p(edit,pos)
            CROSS JOIN LATERAL (SELECT string_to_array(substr(edit->>'path',2),'/') AS path) k
            WHERE pos<=4 AND edit ? 'value' AND jsonb_typeof(edit->'reason')='string' AND length(trim(edit->>'reason'))>0
              AND edit->>'path' ~ '^(/[a-zA-Z0-9_-]+)+$'
              AND ($1 #> path IS NOT NULL OR jsonb_typeof($1 #> path[1:cardinality(path)-1])='object')
        )
        SELECT jsonb_build_object('path',edit->'path','reason',edit->'reason','value',val,'before',before,
                    'brief',brief,'stage',stage->'id'),
               CASE WHEN val='null' THEN $1 #- path ELSE jsonb_set($1,path,val) END,
               CASE WHEN brief THEN (
                  SELECT ARRAY[(payload->>'bad')::bigint-(payload->>'false_pass')::bigint,
                               (payload->>'false_fail')::bigint, (payload->>'samples')::bigint]
                  FROM project_events WHERE project_id=$4 AND kind='rule_evaluated'
                    AND payload->>'batch'=edit->>'batch' AND payload->>'unanswered'='0')
               WHEN edit->>'path' ~ '^/stages/[0-9]+/pass/[0-9]+/value$'
                    AND jsonb_typeof(val)='number' AND jsonb_typeof(before)='number'
                    AND (gate->>'op'='>=' AND val>before OR gate->>'op'='<=' AND val<before)
               THEN (
                  SELECT ARRAY[count(*) FILTER (WHERE bad), count(*) FILTER (WHERE NOT bad)]
                  FROM passed r CROSS JOIN LATERAL (SELECT r.verdict->'report'->'measures'->(gate->>'measure') AS x) m
                  WHERE r.stage_id=stage->>'id'
                    AND CASE WHEN jsonb_typeof(x)='number' THEN CASE WHEN gate->>'op'='>='
                        THEN x::float8 < val::float8 ELSE x::float8 > val::float8 END ELSE true END
                  HAVING bool_and(coalesce(jsonb_typeof(x)='number',false))
               ) END FROM changes ORDER BY pos");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(&base.definition)
        .bind(edits)
        .bind(base.id)
        .bind(&base.project_id)
        .fetch_all(db)
        .await?)
}
