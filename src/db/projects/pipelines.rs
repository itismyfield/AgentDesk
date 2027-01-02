use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::error::Result;
use super::events::{pending_rules, record};
use super::{Project, conflict, invalid, lock, missing, revise, write};
use crate::domain::pipeline::{Use, stage_of};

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    pub uses: Option<Vec<Use>>,
}

impl Revision {
    pub fn uses(&self) -> &[Use] {
        self.uses.as_deref().unwrap_or_default()
    }

    pub fn altered<'a>(&'a self, by: &'a Use, next: &Value) -> Option<&'a str> {
        by.ids()
            .find(|id| stage_of(&self.definition, id) != stage_of(next, id))
    }

    fn carry(&self, draft: &Draft) -> Result<Vec<Use>> {
        let named = |name: &String| self.uses().iter().any(|by| by.name == *name);
        if let Some(name) = draft.detach.iter().find(|name| !named(name)) {
            let rule = format!("떼어 낼 묶음({name})이 지금 정의에 없어요.");
            return Err(invalid("shared_stage_unknown", rule).with_context("name", name));
        }
        let fresh: BTreeSet<&str> = draft.uses.iter().flat_map(Use::ids).collect();
        let mut uses = draft.uses.clone();
        for by in self.uses() {
            let plain = |id: &str| !fresh.contains(id) && stage_of(&draft.definition, id).is_some();
            if draft.detach.contains(&by.name) || !by.ids().any(plain) {
                continue;
            }
            let replaced = by.ids().find(|id| !plain(id));
            if let Some(stage) = replaced.or_else(|| self.altered(by, &draft.definition)) {
                let (from, n) = (&by.project, by.revision);
                let from = if from.is_empty() { "원본" } else { from };
                let rule = format!(
                    "{stage} 단계는 {from} 프로젝트의 {n}번째 정의에서 가져왔어요. \
                    원본에서 고치거나 묶음({})을 떼어 낸 뒤 고쳐 주세요.",
                    by.name
                );
                return Err(
                    refused_use("shared_stage_changed", by, rule).with_context("stage", stage)
                );
            }
            uses.push(by.clone());
        }
        distinct(&uses)?;
        Ok(uses)
    }
}

impl From<Revision> for Draft {
    fn from(copied: Revision) -> Self {
        Self {
            definition: copied.definition,
            uses: copied.uses.unwrap_or_default(),
            detach: Vec::new(),
        }
    }
}

fn refused_use(reason: &str, by: &Use, rule: String) -> ProjectError {
    let refused = invalid(reason, rule)
        .with_context("name", &by.name)
        .with_context("revision", by.revision);
    match &*by.project {
        "" => refused,
        project => refused.with_context("project", project),
    }
}

fn distinct(uses: &[Use]) -> Result<()> {
    let mut names = BTreeSet::new();
    let Some(by) = uses.iter().find(|by| !names.insert(&by.name)) else {
        return Ok(());
    };
    let rule = format!("묶음 이름({})이 겹치니 다르게 적어 주세요.", by.name);
    Err(refused_use("shared_stage_name_repeated", by, rule))
}

async fn origin(
    conn: &mut PgConnection,
    project: &str,
    revision: Option<i64>,
    owner: &str,
) -> Result<Option<Option<Revision>>> {
    let row: Option<Option<Json<Revision>>> = sqlx::query_scalar(
        "SELECT to_jsonb(r) FROM projects p
         LEFT JOIN project_pipeline_revisions r
             ON r.project_id = p.id AND r.revision = COALESCE($2, p.pipeline_revision)
         WHERE p.id = $1 AND (NOT p.private OR p.owner_user_id = $3)",
    )
    .bind(project)
    .bind(revision)
    .bind(owner)
    .fetch_optional(conn)
    .await?;
    Ok(row.map(|revision| revision.map(|row| row.0)))
}

pub async fn veil(conn: &mut PgConnection, revisions: &mut [Revision]) -> Result<()> {
    let listed = revisions.iter().flat_map(Revision::uses);
    let listed: Vec<&str> = listed.map(|by| &*by.project).collect();
    let visible: BTreeSet<String> = sqlx::query_scalar(
        "SELECT o.id FROM projects o JOIN projects p ON p.id = $2
         WHERE o.id = ANY($1) AND (NOT o.private OR o.owner_user_id = p.owner_user_id)",
    )
    .bind(&listed)
    .bind(revisions.first().map(|by| &*by.project_id))
    .fetch_all(conn)
    .await?
    .into_iter()
    .collect();
    let uses = revisions.iter_mut().flat_map(|by| by.uses.iter_mut());
    for by in uses.flatten().filter(|by| !visible.contains(&by.project)) {
        by.project.clear();
    }
    Ok(())
}

async fn fetch(conn: &mut PgConnection, (id, owner): (&str, &str), by: &Use) -> Result<Vec<Value>> {
    let (from, n) = (&by.project, by.revision);
    if from == id {
        let rule = "자기 프로젝트의 단계는 묶음으로 가져올 수 없어요.";
        return Err(refused_use("shared_stage_self", by, rule.to_owned()));
    }
    let gone = |what: String| refused_use("shared_stage_missing", by, what);
    let found = origin(conn, from, Some(n), owner).await?;
    let source = found.ok_or_else(|| gone(format!("원본 프로젝트({from})를 찾지 못했어요.")))?;
    let source = source.ok_or_else(|| gone(format!("{from} 프로젝트에 {n}번째 정의가 없어요.")))?;
    let first = source.uses().iter().find_map(|first| {
        let stage = first.ids().find(|id| by.stages.iter().any(|s| s == id))?;
        Some((first.clone(), stage))
    });
    if let Some((mut first, stage)) = first {
        let mut rule = format!("{from}의 {stage} 단계도 가져온 단계예요.");
        if origin(conn, &first.project, None, owner).await?.is_some() {
            rule += &format!(
                " 첫 원본인 {} 프로젝트의 {}번째 정의에서 바로 가져와 주세요.",
                first.project, first.revision
            );
        } else {
            first.project.clear();
        }
        return Err(refused_use("shared_stage_nested", by, rule)
            .with_context("stage", stage)
            .with_context("origin", first));
    }
    let lost = |id: &&String| stage_of(&source.definition, id).is_none();
    if let Some(stage) = by.stages.iter().find(lost) {
        let rule = format!("{from}의 {n}번째 정의에 {stage} 단계가 없어요.");
        return Err(gone(rule).with_context("stage", stage));
    }
    let stages = by.expand(&source.definition);
    stages.map_err(|problem| refused(vec![problem]))
}

pub async fn expand(
    conn: &mut PgConnection,
    consumer: (&str, &str),
    source: &Value,
    detach: Vec<String>,
) -> Result<Draft> {
    let mut draft = Draft {
        detach,
        ..Draft::from(source)
    };
    let Some(written) = source["stages"].as_array() else {
        return Ok(draft);
    };
    let mut stages = Vec::new();
    for (index, stage) in written.iter().enumerate() {
        let shared = Use::read(&format!("stages[{index}]"), stage);
        match shared.map_err(|problem| refused(vec![problem]))? {
            None => stages.push(stage.clone()),
            Some(by) => {
                stages.extend(fetch(conn, consumer, &by).await?);
                draft.uses.push(by);
            }
        }
    }
    distinct(&draft.uses)?;
    draft.definition["stages"] = Value::Array(stages);
    Ok(draft)
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "PipelineUseUpdate"))]
pub struct UseUpdate {
    name: String,
    revision: i64,
}

pub async fn updates(
    conn: &mut PgConnection,
    current: &Revision,
    owner: &str,
) -> Result<Vec<UseUpdate>> {
    let mut updates = Vec::new();
    for by in current.uses() {
        let found = origin(conn, &by.project, None, owner).await?;
        let newer = |latest: &Revision| latest.revision > by.revision;
        let Some(latest) = found.flatten().filter(newer) else {
            continue;
        };
        let own: Option<Vec<_>> = by
            .ids()
            .map(|id| stage_of(&current.definition, id).cloned())
            .collect();
        if by.expand(&latest.definition).ok() != own {
            updates.push(UseUpdate {
                name: by.name.clone(),
                revision: latest.revision,
            });
        }
    }
    Ok(updates)
}

pub use super::{Draft, ProjectError, parse_definition as parse, refused};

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

pub async fn history(pool: &PgPool, project: &str) -> Result<Vec<Revision>> {
    let mut rows: Vec<Json<Revision>> = sqlx::query_scalar(
        "SELECT (to_jsonb(r) - 'definition') || jsonb_build_object('reason',
             concat_ws(E'\n', r.reason, (SELECT string_agg(payload->>'reason', E'\n' ORDER BY seq)
                 FROM project_events WHERE project_id=$1 AND kind='rule_declined'
                 AND payload->'revision'=to_jsonb(r.revision))))
         FROM project_pipeline_revisions r WHERE project_id = $1 ORDER BY revision DESC",
    )
    .bind(project)
    .fetch_all(pool)
    .await?;
    if let Some(Json(latest)) = rows.first_mut()
        && let Some((_, count, false)) =
            trial(&mut *pool.acquire().await?, project, latest.revision).await?
    {
        let done = count.min(TRIAL_ITEMS);
        latest
            .reason
            .insert_str(0, &format!("구현 설명 시험 중 {done}/{TRIAL_ITEMS} · "));
    }
    let mut rows: Vec<Revision> = rows.into_iter().map(|row| row.0).collect();
    veil(&mut *pool.acquire().await?, &mut rows).await?;
    Ok(rows)
}

pub async fn candidates(pool: &PgPool, project: &str) -> Result<Vec<Value>> {
    let saved = sqlx::query_scalar(
        "SELECT DISTINCT listed.by - 'level' - 'rework'
         FROM project_pipeline_revisions, LATERAL (
             SELECT jsonb_path_query(definition, '$.roles.*[*]')
             UNION ALL SELECT jsonb_path_query(definition, '$.stages[*].run.candidates[*]')
         ) listed(by) WHERE project_id = $1",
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
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    definition: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    uses: Option<Vec<Use>>,
}

pub async fn save(
    pool: &PgPool,
    project: &str,
    wanted: (i64, bool),
    source: impl Into<Draft>,
    actor: &str,
    why: &str,
    workspaces: &super::Workspaces,
) -> Result<Saved> {
    let draft = source.into();
    let mut tx = pool.begin().await?;
    let mut p = lock(&mut tx, project).await?;
    let saved = save_locked(
        &mut tx,
        &mut p,
        wanted,
        &draft,
        Change::Manual(actor),
        why,
        workspaces,
    )
    .await?;
    tx.commit().await?;
    Ok(saved)
}

pub enum Change<'a> {
    Manual(&'a str),
    Reviewed(&'a str),
    Promotion,
}

pub async fn save_locked(
    tx: &mut PgConnection,
    project: &mut Project,
    (expected, dry_run): (i64, bool),
    draft: &Draft,
    change: Change<'_>,
    reason: &str,
    workspaces: &super::Workspaces,
) -> Result<Saved> {
    project.edit_at(tx, false).await?;
    let current = get(tx, &project.id, project.pipeline_revision).await?;
    if expected != project.pipeline_revision {
        let changed = conflict(
            "pipeline_revision_conflict",
            "정의가 그사이 바뀌었습니다. 다시 읽고 고치세요.",
        );
        return Err(changed
            .with_context("expected_revision", expected)
            .with_context("current_revision", current.revision)
            .with_context("current_actor", current.actor));
    }
    let mut shown = current.clone();
    veil(tx, std::slice::from_mut(&mut shown)).await?;
    let told = shown.carry(draft)?;
    let uses = current.carry(draft)?;
    if !project.goals.is_empty() {
        project.check_goals(workspaces, &parse(&draft.definition)?)?;
    }
    let (new_definition_items, old_definition_items): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE pipeline_revision_id IS NULL AND status NOT IN ('done','cancelled')),
                count(*) FILTER (WHERE pipeline_revision_id IS NOT NULL AND status NOT IN ('done','cancelled'))
         FROM project_items WHERE project_id = $1 AND eval IS NULL",
    ).bind(&project.id).fetch_one(&mut *tx).await?;
    if !dry_run {
        let id = &project.id;
        let actor = match change {
            Change::Manual(actor) | Change::Reviewed(actor) => actor,
            Change::Promotion => "server",
        };
        let blocks = |r: &Value| r["actor"] == actor && r["revision"] == expected;
        if matches!(change, Change::Manual(_))
            && pending_rules(tx, id, true).await?.iter().any(blocks)
        {
            let rule = "검토 수정안은 사용자가 선택해야 합니다.";
            return Err(conflict("rule_approval_required", rule));
        }
        if !matches!(change, Change::Promotion)
            && let Some(trial) = active_trial(tx, id, expected).await?
        {
            let note = json!({"revision":expected, "trial":trial["trial"],
                "reason":format!("단계 정의가 바뀌어 구현 설명 시험 종료 · {reason}")});
            record(tx, project.at(), "rule_declined", actor, note).await?;
        }
        project.pipeline_revision += 1;
        revise(tx, project, (&draft.definition, &uses), actor, reason).await?;
        write(tx, project).await?;
        let saved = json!({"revision": project.pipeline_revision, "reason": reason});
        record(tx, project.at(), "pipeline_saved", actor, saved).await?;
    }
    let shared = !draft.uses.is_empty() || !draft.detach.is_empty();
    Ok(Saved {
        dry_run,
        revision: project.pipeline_revision,
        new_definition_items,
        old_definition_items,
        definition: shared.then(|| draft.definition.clone()),
        uses: shared.then_some(told),
    })
}

pub(super) const JUDGED: &str = "WITH RECURSIVE judged AS (
             SELECT j.id, j.item_uid, j.stage_id, j.outcome, j.settled_at, j.input, m.id AS made,
                 m.accepted_by, m.failures, v.definition->'stages' AS stages, s.at
             FROM project_items i JOIN stage_runs j ON j.item_uid = i.uid
             JOIN project_pipeline_revisions v ON v.id = j.pipeline_revision_id
             JOIN LATERAL jsonb_array_elements(v.definition->'stages') WITH ORDINALITY s(stage, at)
                 ON s.stage->>'id' = j.stage_id
             JOIN stage_runs m ON m.item_uid = i.uid AND m.stage_id = s.stage->>'judges'
                 AND j.input->'refs' @> jsonb_build_array(jsonb_build_object('run_id', m.id))
             WHERE i.project_id = $1 AND i.eval IS NULL AND j.executor->>'type' = 'agent'
         ), seen AS (
             SELECT id, input FROM judged WHERE outcome = 'passed'
             UNION
             SELECT s.id, r.input FROM seen s, jsonb_array_elements(s.input->'refs') f
             JOIN stage_runs r ON r.id = (f->>'run_id')::UUID
         ), redone AS (
             SELECT DISTINCT ON (m.id) j.id, j.stage_id, j.item_uid
             FROM seen s JOIN judged j ON j.id = s.id
             JOIN stage_runs m ON s.input->'refs' @> jsonb_build_array(jsonb_build_object('run_id', m.id))
             WHERE m.item_uid = j.item_uid AND m.failures @> '[{\"from\": null}]'
             ORDER BY m.id, j.settled_at DESC
         ), later AS (
             SELECT j.id, f->>'class' AS class FROM judged j CROSS JOIN jsonb_array_elements(j.failures) f
             JOIN stage_runs b ON b.id = (f->>'from')::UUID AND b.outcome = 'failed'
             JOIN jsonb_array_elements(j.stages) WITH ORDINALITY n(stage, at)
                 ON n.stage->>'id' = b.stage_id AND n.at > j.at
             WHERE j.outcome = 'passed'
         )";

pub(super) const FINDINGS: &str = "attempts AS (
            SELECT r.id, r.item_uid, r.stage_id AS stage, i.id AS item, r.verdict->'report' AS report, s, signal.kind,
                   r.input->'ask'->'question' AS question, r.verdict->'choice' AS choice,
                   (SELECT string_agg(why,' · ') FROM jsonb_array_elements_text(jsonb_path_query_array(r.failures,'$[*].reasons[*]')) why) AS reasons,
                   CASE WHEN s->>'criteria'='acceptance' THEN i.pinned_spec->'acceptance' END AS pinned
            FROM project_items i JOIN stage_runs r ON i.uid=r.item_uid
            JOIN project_pipeline_revisions v ON v.id=r.pipeline_revision_id
            LEFT JOIN jsonb_array_elements(v.definition->'stages') s ON s->>'id'=r.stage_id
            CROSS JOIN LATERAL (
                SELECT 'failed' AS kind WHERE r.outcome='failed' AND r.kind='work'
                UNION ALL SELECT 'overruled' WHERE r.id IN (SELECT id FROM redone UNION SELECT id FROM later
                    UNION SELECT id FROM judged WHERE outcome='failed' AND accepted_by<>made)
                UNION ALL SELECT 'question' WHERE EXISTS (
                    SELECT 1 FROM decision_requests q JOIN decision_publication_status p USING(request_id)
                    WHERE q.stage_run_id=r.id AND p.state='disabled' AND nullif(p.forum_message_id,'') IS NOT NULL)
            ) signal
            WHERE i.project_id=$1 AND i.eval IS NULL AND v.project_id=$1 AND v.revision=$2
                AND coalesce(r.outcome,'') NOT IN ('not_started','cancelled','superseded')
                AND r.verdict->'report'->>'limited' IS DISTINCT FROM 'true'
                AND r.verdict->'report'->>'started' IS DISTINCT FROM 'false'
        ), findings AS (
            SELECT a.*, c.criterion, pin->>'text' AS sentence FROM attempts a
            LEFT JOIN LATERAL (
                SELECT f->>'id' AS criterion FROM jsonb_array_elements(coalesce(report->'criteria','[]')
                    || jsonb_path_query_array(report,'$.candidates.*.criteria[*]')) f
                    WHERE f->>'pass'='false' OR kind='overruled' AND a.report->>'status'='ok'
                UNION SELECT g->>'measure' FROM jsonb_array_elements(s->'pass') g
                    CROSS JOIN LATERAL (SELECT report->'measures'->(g->>'measure') AS val) m
                    WHERE kind='failed' AND val IS NOT NULL AND CASE g->>'op'
                        WHEN '>=' THEN val < g->'value' WHEN '<=' THEN val > g->'value' ELSE val <> g->'value' END
            ) c ON true LEFT JOIN jsonb_array_elements(pinned) pin ON pin->>'id'=c.criterion
        )";

pub const TRIAL_ITEMS: i64 = 3;

pub async fn active_trial(
    db: &mut PgConnection,
    project: &str,
    revision: i64,
) -> Result<Option<Value>> {
    Ok(sqlx::query_scalar(
        "SELECT payload FROM project_events e WHERE project_id=$1 AND kind='rule_trial'
         AND payload->'revision'=to_jsonb($2::bigint) AND NOT EXISTS (
             SELECT 1 FROM project_events d WHERE d.project_id=$1 AND d.kind='rule_declined'
             AND d.payload->'trial'=e.payload->'trial') ORDER BY seq DESC LIMIT 1",
    )
    .bind(project)
    .bind(revision)
    .fetch_optional(db)
    .await?)
}

pub async fn trial(
    db: &mut PgConnection,
    project: &str,
    revision: i64,
) -> Result<Option<(Value, i64, bool)>> {
    let Some(trial) = active_trial(db, project, revision).await? else {
        return Ok(None);
    };
    let sql = format!("{JUDGED}, {FINDINGS}, tested AS (
        SELECT m.item_uid, m.pipeline_revision_id, m.outcome, m.revoked_at, i.status
        FROM stage_runs m JOIN project_items i ON i.uid=m.item_uid
        WHERE i.project_id=$1 AND i.eval IS NULL AND m.kind='work' AND m.stage_id=$3::jsonb->>'stage'
          AND m.evidence->'brief_trial'->'trial'=$3->'trial' AND i.pipeline_revision_id=m.pipeline_revision_id)
        SELECT count(DISTINCT t.item_uid), EXISTS (
            SELECT 1 FROM findings f JOIN tested m USING(item_uid)
            WHERE f.kind='failed' AND f.stage=$3->'target'->>'stage'
              AND f.criterion IS NOT DISTINCT FROM $3->'target'->>'criterion')
        FROM tested t JOIN stage_runs r USING(item_uid,pipeline_revision_id)
        WHERE t.status IN ('running','done') AND t.outcome='passed' AND t.revoked_at IS NULL
          AND r.kind='work' AND r.stage_id=$3->'target'->>'stage' AND r.outcome='passed' AND r.revoked_at IS NULL");
    let (count, failed) = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(project)
        .bind(revision)
        .bind(&trial)
        .fetch_one(db)
        .await?;
    Ok(Some((trial, count, failed)))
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
                    'brief',brief,'stage',stage->'id','group',edit->'group'),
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
