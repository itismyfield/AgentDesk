use sqlx::PgConnection;
use sqlx::types::Json;

use super::error::Result;
use super::items::Item;
use crate::domain::pipeline::{Case, WaitReason};

const WHY: &str = "repeat_reason";

#[derive(sqlx::FromRow)]
struct Shipped {
    fixes: i64,
    elsewhere: bool,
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
    let shipped: Shipped = sqlx::query_as(
        "WITH same AS (
             SELECT uid, COALESCE(pinned_spec->'acceptance', acceptance) AS acceptance
             FROM project_items
             WHERE eval IS NULL AND (uid = $1 OR repo = $2 AND issue_number = $3)),
         fixes AS (
             SELECT same.uid, MAX(r.settled_at) AS at
             FROM same JOIN stage_runs r ON r.item_uid = same.uid
             JOIN project_pipeline_revisions v ON v.id = r.pipeline_revision_id
             WHERE r.kind = 'work' AND r.executor->>'tool' = 'deploy_release'
               AND r.outcome IN ('passed', 'rejected') AND r.outputs IS NOT NULL
               AND EXISTS (
                   SELECT 1 FROM jsonb_array_elements(COALESCE((
                       SELECT e.payload->'acceptance' FROM project_events e
                       WHERE e.item_uid = same.uid AND e.kind = 'item_repinned'
                         AND e.payload ? 'acceptance' AND e.created_at > r.settled_at
                       ORDER BY e.seq LIMIT 1), same.acceptance)) was
                   JOIN jsonb_array_elements($4) want
                     ON regexp_replace(was->>'text', '\\s', '', 'g')
                      = regexp_replace(want->>'text', '\\s', '', 'g'))
             GROUP BY same.uid, COALESCE((
                 SELECT ref->>'run_id' FROM jsonb_array_elements(r.input->'refs') ref
                 WHERE ref->>'stage' = v.definition->>'release_after' LIMIT 1), r.id::text))
         SELECT COUNT(*) AS fixes, COALESCE(bool_or(uid <> $1), false) AS elsewhere,
             EXISTS (
                 SELECT 1 FROM same JOIN stage_runs made ON made.item_uid = same.uid
                 JOIN project_pipeline_revisions v ON v.id = made.pipeline_revision_id
                 CROSS JOIN LATERAL jsonb_array_elements(v.definition->'stages') design
                 CROSS JOIN LATERAL jsonb_array_elements(v.definition->'stages') review
                 JOIN stage_runs judged ON judged.item_uid = made.item_uid
                     AND judged.stage_id = review->>'id'
                 WHERE design->>'id' = made.stage_id AND review->>'judges' = made.stage_id
                   AND (made.stage_id = 'design'
                        OR design->'run'->>'agent' IN ('design', 'designer'))
                   AND made.kind = 'work' AND made.outcome = 'passed'
                   AND made.executor->>'type' = 'agent'
                   AND made.reserved_at > (SELECT MAX(at) FROM fixes)
                   AND judged.kind = 'work' AND judged.outcome = 'passed'
                   AND judged.executor->>'type' = 'agent'
                   AND judged.executor->>'provider' <> made.executor->>'provider'
                   AND judged.input->'refs' @>
                       jsonb_build_array(jsonb_build_object('run_id', made.id))) AS redesigned
         FROM fixes",
    )
    .bind(item.uid)
    .bind(&item.repo)
    .bind(item.issue_number)
    .bind(Json(&case.spec.acceptance))
    .fetch_one(conn)
    .await?;
    let told = item.spec.input[WHY].as_str();
    let told = told.is_some_and(|why| !why.trim().is_empty());
    Ok(match shipped.fixes {
        0 => None,
        1 => (shipped.elsewhere && !told).then_some(WaitReason::RepeatReason),
        _ => (!shipped.redesigned).then_some(WaitReason::RepeatDesign),
    })
}
