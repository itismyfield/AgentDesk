use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::error::Result;
use super::events::{pending_rules, record};
use super::{Project, ProjectError, conflict, find, invalid, lock, missing, revise, write};
use crate::domain::pipeline::{Problem, Use, content, expand as unfold};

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
    pub uses: Option<Vec<Shared>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "PipelineShared"))]
pub struct Shared {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    pub project: Option<String>,
    pub revision: i64,
    pub bind: BTreeMap<String, String>,
    pub stages: Vec<SharedStage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    pub newer: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "PipelineSharedStage"))]
pub struct SharedStage {
    pub source: String,
    pub id: String,
    pub source_digest: String,
    pub digest: String,
}

#[derive(Clone, Debug, Default)]
pub struct Expanded {
    pub definition: Value,
    pub uses: Vec<Shared>,
    asked: bool,
}

impl Expanded {
    pub fn plain(definition: Value) -> Self {
        Self {
            definition,
            ..Self::default()
        }
    }

    pub(super) fn stored(&self) -> Option<Json<&Vec<Shared>>> {
        (!self.uses.is_empty()).then_some(Json(&self.uses))
    }

    pub async fn answer(
        &self,
        conn: &mut PgConnection,
        owner: &str,
    ) -> Result<(Option<Value>, Option<Vec<Shared>>)> {
        if !self.asked {
            return Ok((None, None));
        }
        let mut uses = self.uses.clone();
        for shared in &mut uses {
            shared.hide(conn, owner).await?;
        }
        Ok((Some(self.definition.clone()), Some(uses)))
    }
}

impl From<Revision> for Expanded {
    fn from(saved: Revision) -> Self {
        Self {
            uses: saved.uses.unwrap_or_default(),
            ..Self::plain(saved.definition)
        }
    }
}

fn stage_of<'a>(definition: &'a Value, id: &str) -> Option<&'a Value> {
    let mut stages = definition["stages"].as_array()?.iter();
    stages.find(|stage| stage["id"] == id)
}

impl Shared {
    pub async fn hide(&mut self, conn: &mut PgConnection, owner: &str) -> Result<Option<Project>> {
        let Some(id) = &self.project else {
            return Ok(None);
        };
        let from = Some(find(conn, id).await?).filter(|from| from.shows_to(owner));
        self.project = from.as_ref().map(|from| from.id.clone());
        Ok(from)
    }

    pub async fn show(&mut self, conn: &mut PgConnection, owner: &str) -> Result<()> {
        let Some(from) = self.hide(conn, owner).await? else {
            return Ok(());
        };
        if from.pipeline_revision == self.revision {
            return Ok(());
        }
        let latest = get(conn, &from.id, from.pipeline_revision)
            .await?
            .definition;
        let same = |by: &SharedStage| {
            stage_of(&latest, &by.source).is_some_and(|stage| content(stage) == by.source_digest)
        };
        if !self.stages.iter().all(same) {
            self.newer = Some(from.pipeline_revision);
        }
        Ok(())
    }

    async fn frozen(
        &self,
        conn: &mut PgConnection,
        owner: &str,
        stages: Vec<String>,
    ) -> Result<ProjectError> {
        let listed = stages.join(", ");
        let rule = |place: &str| {
            format!(
                "‘{}’ 묶음에서 가져온 {listed} 단계는 여기서 고칠 수 없어요. \
                {place}에서 고치거나 묶음을 떼어 내세요.",
                self.name
            )
        };
        let refused = self.refuse(conn, owner, "shared_stage_changed", rule);
        Ok(refused.await?.with_context("stages", stages))
    }

    fn changed(&self, definition: &Value) -> Vec<String> {
        let differs = |by: &&SharedStage| {
            stage_of(definition, &by.id).is_none_or(|stage| content(stage) != by.digest)
        };
        let changed = self.stages.iter().filter(differs);
        changed.map(|by| by.id.clone()).collect()
    }

    async fn refuse(
        &self,
        conn: &mut PgConnection,
        owner: &str,
        reason: &str,
        rule: impl FnOnce(&str) -> String,
    ) -> Result<ProjectError> {
        let mut shown = self.clone();
        shown.hide(conn, owner).await?;
        let place = shown.project.as_ref();
        let place = place.map_or("원본 프로젝트".to_owned(), |id| format!("원본({id})"));
        let refused = invalid(reason, rule(&place))
            .with_context("name", &shown.name)
            .with_context("revision", shown.revision);
        Ok(match shown.project {
            Some(project) => refused.with_context("project", project),
            None => refused,
        })
    }
}

fn stale(project: &Project, expected: i64, actor: &str) -> ProjectError {
    conflict(
        "pipeline_revision_conflict",
        "정의가 그사이 바뀌었습니다. 다시 읽고 고치세요.",
    )
    .with_context("expected_revision", expected)
    .with_context("current_revision", project.pipeline_revision)
    .with_context("current_actor", actor)
}

async fn import(conn: &mut PgConnection, owner: &str, by: &Use) -> Result<(Vec<Value>, Shared)> {
    let from = find(conn, &by.project).await?;
    if !from.shows_to(owner) {
        return Err(missing("project", &by.project));
    }
    let source = get(conn, &from.id, by.revision).await?;
    let nested = source.uses.iter().flatten().find_map(|first| {
        let taken = |stage: &&SharedStage| by.stages.contains(&stage.id);
        Some((first, first.stages.iter().find(taken)?))
    });
    if let Some((first, stage)) = nested {
        let rule = |place: &str| {
            format!(
                "{} 단계는 {}도 가져온 단계예요. {place}에서 바로 가져오세요.",
                stage.id, from.id
            )
        };
        let refused = first
            .refuse(conn, owner, "shared_stage_nested", rule)
            .await?;
        return Err(refused.with_context("stages", [&stage.source]));
    }
    let within = |mut problem: Problem| {
        problem.at = format!("uses.{}.{}", by.name, problem.at);
        problem
    };
    let stages = unfold(&source.definition, &by.stages, &by.bind)
        .map_err(|problems| refused(problems.into_iter().map(within).collect()))?;
    let pairs = by.stages.iter().zip(&stages);
    let pairs = pairs.filter_map(|(id, stage)| {
        Some(SharedStage {
            source: id.clone(),
            id: stage["id"].as_str()?.to_owned(),
            source_digest: content(stage_of(&source.definition, id)?),
            digest: content(stage),
        })
    });
    let shared = Shared {
        name: by.name.clone(),
        project: Some(from.id),
        revision: by.revision,
        bind: by.bind.clone(),
        stages: pairs.collect(),
        newer: None,
    };
    Ok((stages, shared))
}

pub async fn expand(
    conn: &mut PgConnection,
    (id, owner): (&str, &str),
    base: Option<(&Project, i64)>,
    source: &Value,
    detach: &[String],
) -> Result<Expanded> {
    let written = source["stages"].as_array().map_or(&[][..], Vec::as_slice);
    let entries = written.iter().enumerate();
    let entries: Result<Vec<_>, _> = entries.map(|(at, by)| Use::read(at, by)).collect();
    let entries = entries.map_err(|problem| refused(vec![problem]))?;
    let asked = !detach.is_empty() || entries.iter().any(Option::is_some);
    let saved: Option<Json<Vec<Shared>>> = match base {
        Some((_, expected)) => sqlx::query_scalar(
            "SELECT uses FROM project_pipeline_revisions WHERE project_id = $1 AND revision = $2",
        )
        .bind(id)
        .bind(expected)
        .fetch_optional(&mut *conn)
        .await?
        .flatten(),
        None => None,
    };
    if !asked && saved.is_none() {
        return Ok(Expanded::plain(source.clone()));
    }
    if let Some((project, expected)) = base.filter(|(by, at)| by.pipeline_revision != *at) {
        let current = get(conn, id, project.pipeline_revision).await?;
        return Err(stale(project, expected, &current.actor));
    }
    if written.len() > 30 {
        let (at, code) = ("stages".to_owned(), "malformed");
        let detail = "단계는 1개에서 30개까지 넣어 주세요.".to_owned();
        return Err(refused(vec![Problem { at, code, detail }]));
    }
    let (mut stages, mut kept, mut fresh) = (Vec::new(), Vec::new(), Vec::<Shared>::new());
    for (index, (stage, by)) in written.iter().zip(entries).enumerate() {
        let Some(by) = by else {
            stages.push(stage.clone());
            kept.push(stage.clone());
            continue;
        };
        if fresh.iter().any(|shared| shared.name == by.name) {
            let (at, code) = (format!("stages[{index}].use.name"), "duplicate_name");
            let detail = format!("{} 묶음이 둘 이상이니 이름을 다르게 적어 주세요.", by.name);
            return Err(refused(vec![Problem { at, code, detail }]));
        }
        if by.project == id {
            let rule = "자기 프로젝트의 단계는 가져올 수 없어요.";
            return Err(invalid("shared_stage_self", rule).with_context("name", by.name));
        }
        let (made, shared) = import(conn, owner, &by).await?;
        stages.extend(made);
        fresh.push(shared);
    }
    let saved = saved.map_or_else(Vec::new, |saved| saved.0);
    if let Some(name) = detach
        .iter()
        .find(|name| !saved.iter().any(|by| by.name == **name))
    {
        let rule = format!("{name} 묶음이 없으니 떼어 낼 이름을 확인해 주세요.");
        return Err(invalid("shared_stage_not_found", rule).with_context("name", name));
    }
    let own = json!({ "stages": kept });
    let mut uses = Vec::new();
    for shared in saved {
        let replaced = fresh.iter().any(|by| by.name == shared.name);
        if replaced || detach.contains(&shared.name) {
            continue;
        }
        let changed = shared.changed(&own);
        let gone = |by: &SharedStage| stage_of(&own, &by.id).is_none();
        if changed.is_empty() {
            uses.push(shared);
        } else if !shared.stages.iter().all(gone) {
            return Err(shared.frozen(conn, owner, changed).await?);
        }
    }
    uses.extend(fresh);
    let mut definition = source.clone();
    definition["stages"] = Value::Array(stages);
    Ok(Expanded {
        definition,
        uses,
        asked,
    })
}

pub async fn touched(
    conn: &mut PgConnection,
    owner: &str,
    base: &Revision,
    definition: &Value,
) -> Result<Option<ProjectError>> {
    for shared in base.uses.iter().flatten() {
        let changed = shared.changed(definition);
        if !changed.is_empty() {
            return Ok(Some(shared.frozen(conn, owner, changed).await?));
        }
    }
    Ok(None)
}

pub use super::{parse_definition as parse, refused};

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
        "SELECT (to_jsonb(r) - 'definition' - 'uses') || jsonb_build_object('reason',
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
    Ok(rows.into_iter().map(|row| row.0).collect())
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
    uses: Option<Vec<Shared>>,
}

pub async fn save(
    pool: &PgPool,
    project: &str,
    wanted: (i64, bool),
    ready: &Expanded,
    actor: &str,
    why: &str,
    workspaces: &super::Workspaces,
) -> Result<Saved> {
    let mut tx = pool.begin().await?;
    let mut p = lock(&mut tx, project).await?;
    let saved = save_locked(
        &mut tx,
        &mut p,
        wanted,
        ready,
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
    ready: &Expanded,
    change: Change<'_>,
    reason: &str,
    workspaces: &super::Workspaces,
) -> Result<Saved> {
    project.edit_at(tx, false).await?;
    if expected != project.pipeline_revision {
        let current = get(tx, &project.id, project.pipeline_revision).await?;
        return Err(stale(project, expected, &current.actor));
    }
    if !project.goals.is_empty() {
        project.check_goals(workspaces, &parse(&ready.definition)?)?;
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
        revise(tx, project, ready, actor, reason).await?;
        write(tx, project).await?;
        let saved = json!({"revision": project.pipeline_revision, "reason": reason});
        record(tx, project.at(), "pipeline_saved", actor, saved).await?;
    }
    let (definition, uses) = ready.answer(tx, &project.owner_user_id).await?;
    Ok(Saved {
        dry_run,
        revision: project.pipeline_revision,
        new_definition_items,
        old_definition_items,
        definition,
        uses,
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
