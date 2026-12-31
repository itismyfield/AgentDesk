use sqlx::PgConnection;
use sqlx::types::Json;

use super::error::Result;
use super::items::Item;
use crate::domain::pipeline::{Case, WaitReason};

const WHY: &str = "repeat_reason";

#[derive(sqlx::FromRow)]
struct Shipped {
    fixes: i64,
    needs_reason: bool,
    redesigned: bool,
}

pub(super) async fn unmet(
    conn: &mut PgConnection,
    item: &Item,
    case: &Case,
) -> Result<Option<WaitReason>> {
    if !case.definition.stages.iter().any(|s| s.implements()) {
        return Ok(None);
    }
    let worked = case.runs.iter().filter(|r| r.worked()).map(|r| r.id);
    let shipped: Vec<Shipped> = sqlx::query_as(
        "WITH same AS (
             SELECT uid, COALESCE(pinned_spec->'acceptance', acceptance) AS acceptance
             FROM project_items
             WHERE uid = $1 OR (eval IS NULL AND repo = $2 AND issue_number = $3)),
         matched AS (
             SELECT r.item_uid, r.id, r.stage_id, r.input, r.executor, r.reserved_at,
                    r.settled_at, v.definition, want.criterion, r.outcome,
                    r.outputs IS NOT NULL AS produced
             FROM same JOIN stage_runs r ON r.item_uid = same.uid
             JOIN project_pipeline_revisions v ON v.id = r.pipeline_revision_id
             CROSS JOIN LATERAL jsonb_array_elements(COALESCE((
                 SELECT e.payload->'acceptance' FROM project_events e
                 WHERE e.item_uid = same.uid AND e.kind = 'item_repinned'
                   AND e.payload ? 'acceptance' AND e.created_at > r.reserved_at
                 ORDER BY e.seq LIMIT 1), same.acceptance)) was
             JOIN (SELECT regexp_replace(value->>'text', '\\s', '', 'g') AS criterion
                   FROM jsonb_array_elements($4)) want
               ON regexp_replace(was->>'text', '\\s', '', 'g') = want.criterion
             WHERE r.kind = 'work'),
         history AS (
             SELECT * FROM matched r WHERE (
                 (r.executor->>'tool' = 'deploy_release'
                  AND r.outcome IN ('passed', 'rejected') AND r.produced)
                 OR (r.executor->>'type' = 'agent' AND r.outcome = 'passed'))),
         fixes AS (
             SELECT criterion, item_uid, MAX(r.settled_at) AS at
             FROM history r WHERE r.executor->>'tool' = 'deploy_release'
             GROUP BY criterion, item_uid, COALESCE((
                 SELECT ref->>'run_id' FROM jsonb_array_elements(r.input->'refs') ref
                 WHERE ref->>'stage' = r.definition->>'release_after' LIMIT 1), r.id::text)),
         totals AS (
             SELECT COUNT(*) AS fixes, bool_or(item_uid <> $1) AS elsewhere,
                    MAX(at) AS last_fix, criterion
             FROM fixes GROUP BY criterion)
         SELECT fixes, elsewhere AND NOT EXISTS (
             SELECT 1 FROM matched m WHERE m.criterion = totals.criterion
               AND m.id = ANY($5)) AS needs_reason,
             EXISTS (
                 SELECT 1 FROM history made
                 CROSS JOIN LATERAL jsonb_array_elements(made.definition->'stages') design
                 CROSS JOIN LATERAL jsonb_array_elements(made.definition->'stages') review
                 JOIN stage_runs judged ON judged.item_uid = made.item_uid
                     AND judged.stage_id = review->>'id'
                 WHERE design->>'id' = made.stage_id AND review->>'judges' = made.stage_id
                   AND (made.stage_id = 'design'
                        OR design->'run'->>'agent' IN ('design', 'designer'))
                   AND made.criterion = totals.criterion
                   AND made.executor->>'type' = 'agent'
                   AND made.reserved_at > totals.last_fix
                   AND judged.kind = 'work' AND judged.outcome = 'passed'
                   AND judged.executor->>'type' = 'agent'
                   AND judged.executor->>'provider' <> made.executor->>'provider'
                   AND judged.input->'refs' @>
                       jsonb_build_array(jsonb_build_object('run_id', made.id))) AS redesigned
         FROM totals",
    )
    .bind(item.uid)
    .bind(&item.repo)
    .bind(item.issue_number)
    .bind(Json(&case.spec.acceptance))
    .bind(worked.collect::<Vec<_>>())
    .fetch_all(conn)
    .await?;
    let told = item.spec.input[WHY].as_str();
    let told = told.is_some_and(|why| !why.trim().is_empty());
    if !told && shipped.iter().any(|s| s.needs_reason) {
        return Ok(Some(WaitReason::RepeatReason));
    }
    let needs_design = shipped.iter().any(|s| s.fixes >= 2 && !s.redesigned);
    Ok(needs_design.then_some(WaitReason::RepeatDesign))
}
