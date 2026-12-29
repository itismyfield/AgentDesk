use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection, PgPool};
use uuid::Uuid;

use super::error::{ProjectError, Result};
use super::events::{self, record};
use super::items::{self, Item};
use super::runs::{self, Open};
use super::{Project, Workspaces, invalid, lock, pipelines};
use crate::domain::pipeline::{Candidate, Executor, ItemStatus, Kind, Outcome, Run, Stage};

use crate::domain::pipeline::{ItemInput, WaitReason};

const EVALUATED: &str = "judge_evaluated";
const TRIES: usize = 4;
const BAD_SAMPLES: i32 = 5;
const SETTLED_DAYS: i64 = 7;
const MODEL_MINUTES: i64 = 10;
const GOOD: [&str; 3] = ["pass", "retry_stage", "wait"];

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvalInput {
    pub stage: String,
    pub candidate: Candidate,
    pub samples: Vec<Sample>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    pub item: ItemInput,
    #[serde(default)]
    pub reports: BTreeMap<String, Value>,
    pub expected: String,
    pub stuck: Option<String>,
    #[serde(default)]
    pub proof: Proof,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Proof {
    pub closed_at: Option<DateTime<Utc>>,
    pub reopened: bool,
    pub follow_ups: Vec<String>,
    pub judged_by: Option<String>,
}

impl Proof {
    fn holds(&self, issue: Option<i64>) -> bool {
        let settled = Utc::now() - Duration::days(SETTLED_DAYS);
        let quiet = !self.reopened && self.follow_ups.is_empty();
        let old = self.closed_at.is_some_and(|at| at <= settled);
        let mut judge = self.judged_by.iter().filter(|_| issue.is_none());
        quiet && (old || judge.any(|by| !by.trim().is_empty()))
    }
}

fn role(stage: &Stage) -> &str {
    let own = stage.role().filter(|_| stage.judges().is_some());
    own.unwrap_or("triage")
}

pub async fn create(
    pool: &PgPool,
    workspaces: &Workspaces,
    project: &str,
    input: EvalInput,
    actor: &str,
) -> Result<Uuid> {
    let mut tx = pool.begin().await?;
    let project = lock(&mut tx, project).await?;
    project.editable()?;
    let revision = pipelines::get(&mut tx, &project.id, project.pipeline_revision).await?;
    let definition = pipelines::parse(&revision.definition)?;
    let stage = definition.stage(&input.stage);
    let role = stage.map_or("", role);
    let gate = stage.and_then(|stage| stage.gate(role, &input.candidate));
    let known = definition
        .roles
        .get(role)
        .is_some_and(|by| by.contains(&input.candidate));
    let Some(gate) = gate.filter(|_| known && !input.samples.is_empty()) else {
        let rule = "판정 단계와 그 역할의 후보, 표본이 있어야 합니다.";
        return Err(invalid("eval_invalid", rule));
    };
    let answers: &[&str] = match role {
        "triage" => &["retry_stage", "wait", "return_to", "ask_human"],
        _ => &["pass", "fail"],
    };
    for (index, sample) in input.samples.iter().enumerate() {
        let known = answers.contains(&&*sample.expected);
        let proven = sample.expected != "pass" || sample.proof.holds(sample.item.issue_number);
        if !known || !proven || sample.stuck.is_some() != (role == "triage") {
            let rule = "통과 표본은 다시 열리거나 이어진 이슈가 없고, 닫은 지 7일이 지났거나 이슈 없이 사람이 판정한 것이어야 합니다.";
            return Err(invalid("sample_invalid", rule).with_context("sample", index));
        }
    }
    let args = (input.stage, Some(input.candidate), input.samples, None);
    let batch = enqueue(&mut tx, workspaces, &project, args, actor, &gate, None).await?;
    tx.commit().await?;
    Ok(batch)
}

pub async fn replay(
    db: &mut PgConnection,
    workspaces: &Workspaces,
    project: &Project,
    base: &pipelines::Revision,
    edit: &Value,
) -> Result<Option<Uuid>> {
    let sql = format!("{}, ranked AS (
        SELECT r.*, first_value(executor) OVER priority AS chosen, row_number() OVER priority AS pos
        FROM passed r WHERE stage_id=$2 AND executor->>'type'='agent'
        WINDOW priority AS (ORDER BY bad DESC, settled_at DESC NULLS LAST, id)), history AS (
        SELECT r.executor-'type' AS candidate, encode(r.input_digest,'hex') AS digest, jsonb_build_object(
            'item',i.pinned_spec || jsonb_build_object('title',i.title,'repo',i.repo,'issue_number',i.issue_number),
            'expected',CASE WHEN r.bad THEN 'fail' ELSE 'pass' END,
            'reports',(SELECT jsonb_object_agg(m.stage_id,m.verdict->'report')
                FROM jsonb_array_elements(r.input->'refs') f JOIN stage_runs m ON m.id=(f->>'run_id')::uuid)
        ) AS sample FROM ranked r JOIN project_items i ON i.uid=r.item_uid
        WHERE r.executor=r.chosen ORDER BY r.pos LIMIT 8)
        SELECT jsonb_build_object('stage',$2::text,'candidate',candidate,'samples',jsonb_agg(sample ORDER BY digest)), array_agg(digest ORDER BY digest)
        FROM history GROUP BY candidate",
        pipelines::PASSED);
    let row: Option<(Value, Vec<String>)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(&base.definition)
        .bind(edit["stage"].as_str())
        .bind(base.id)
        .bind(&project.id)
        .fetch_optional(&mut *db)
        .await?;
    let Some((row, digests)) = row else {
        return Ok(None);
    };
    let Ok(input) = serde_json::from_value::<EvalInput>(row) else {
        return Ok(None);
    };
    if input.candidate.lane.is_some() {
        return Ok(None);
    }
    let mut tx = db.begin().await?;
    let trial = Some((&edit["value"], digests.as_slice()));
    let args = (input.stage, Some(input.candidate), input.samples, None);
    let batch = enqueue(&mut tx, workspaces, project, args, "server", "", trial).await;
    let Ok(batch) = batch else {
        tx.rollback().await?;
        return Ok(None);
    };
    tx.commit().await?;
    Ok(Some(batch))
}

async fn enqueue(
    tx: &mut PgConnection,
    workspaces: &Workspaces,
    project: &Project,
    (stage, candidate, samples, goal): (String, Option<Candidate>, Vec<Sample>, Option<Value>),
    actor: &str,
    gate: &str,
    trial: Option<(&Value, &[String])>,
) -> Result<Uuid> {
    let (batch, of) = (Uuid::new_v4(), samples.len());
    for (index, sample) in samples.into_iter().enumerate() {
        let at = |error: ProjectError| error.with_context("sample", index);
        let item = ItemInput {
            id: format!("eval-{}-{index}", &batch.simple().to_string()[..8]),
            closes_issue: false,
            level: candidate
                .as_ref()
                .map_or(sample.item.level.clone(), |by| by.level.clone()),
            ..sample.item
        };
        let item = items::add(tx, project, item, actor, false)
            .await
            .map_err(at)?;
        let mut open = runs::open(tx, item.uid, true, workspaces).await?;
        let stuck = sample.stuck.as_deref();
        let key = open.case.rehearse(&stage, &sample.reports, stuck);
        let key = key.map_err(|refused| at(refused.into()))?;
        let replayed = open.case.runs.last().map(|run| &run.input_digest);
        if let Some((_, digests)) = trial
            && replayed != digests.get(index)
        {
            return Err(invalid("sample_changed", "지난 판정의 입력과 다릅니다."));
        }
        open.item = Item {
            status: ItemStatus::Running,
            pipeline_revision_id: Some(open.case.revision_id),
            pinned_spec: Some(item.spec),
            eval: Some(json!({
                "batch": batch, "of": of, "stage": stage, "key": key,
                "candidate": candidate, "goal":goal, "judge": gate, "brief": trial.map(|(text, _)| text), "expected": sample.expected,
            })),
            ..open.item
        };
        open.save(tx, actor).await?;
    }
    if let Some(goal) = goal {
        record(tx, project.at(), "goal_measuring", actor, goal).await?;
        return Ok(batch);
    }
    let asked = json!({"batch": batch, "stage": stage, "samples": of});
    record(tx, project.at(), "eval_asked", actor, asked).await?;
    Ok(batch)
}

fn answer<'a>(open: &'a Open, eval: &Value) -> Option<Option<&'a str>> {
    if eval["goal"].is_object() {
        return measurement(open, &eval["goal"]).map(|_| None);
    }
    let trial = eval["brief"].is_string();
    let mut errors = 0;
    let asked = |run: &&Run| run.agent().is_some() || run.kind == Kind::Triage;
    for run in open.case.runs.iter().filter(asked) {
        match run.outcome {
            _ if run.executor == Executor::Decision => return Some(Some("ask_human")),
            Some(Outcome::Passed) => return Some(Some("pass")),
            Some(Outcome::Failed) => return Some(Some("fail")),
            Some(Outcome::NeedsDecision) => return Some(None),
            Some(Outcome::Granted) => return Some(run.verdict.as_ref()?.choice.as_deref()),
            Some(_) if trial => return Some(None),
            Some(Outcome::Errored) => errors += 1,
            _ => {}
        }
    }
    let status = open.item.status_reason.as_ref();
    let waiting = status.map(|s| &s["waiting"][0]["reason"]);
    let blocked = waiting.is_some_and(|w| !w.is_null() && *w != json!(WaitReason::AgentRunsFull));
    (errors >= TRIES || trial && blocked && !open.case.runs.iter().any(Run::open)).then_some(None)
}

pub fn unasked(open: &Open) -> Option<(&str, &str)> {
    let eval = open.item.eval.as_ref()?;
    let busy = open.case.runs.iter().any(Run::open);
    let place = eval["stage"].as_str().zip(eval["key"].as_str());
    place.filter(|_| !busy && answer(open, eval).is_none())
}

fn unnamed(open: &Open) -> bool {
    let since = open.case.now - Duration::minutes(MODEL_MINUTES);
    let spoken = |run: &&Run| run.evidence["turn_id"].is_string();
    let mut spoken = open.case.runs.iter().filter(spoken);
    spoken.any(|run| run.evidence["model"].is_null() && run.settled_at > Some(since))
}

pub async fn conclude(pool: &PgPool, opened: &[Open]) -> Result<()> {
    let mut batches: BTreeMap<&str, Vec<(&Value, &Open)>> = BTreeMap::new();
    for open in opened {
        let eval = open.item.eval.as_ref();
        if let Some((batch, eval)) = eval.and_then(|eval| Some((eval["batch"].as_str()?, eval))) {
            batches.entry(batch).or_default().push((eval, open));
        }
    }
    for samples in batches.into_values() {
        let (eval, first) = samples[0];
        if eval["goal"].is_object() {
            if let Some(result) = measurement(first, &eval["goal"]) {
                let mut tx = pool.begin().await?;
                let project = lock(&mut tx, &first.project.id).await?;
                if !project.live() {
                    continue;
                }
                let ended = sqlx::query(
                    "UPDATE project_items SET status='done' WHERE uid=$1 AND status='running'",
                )
                .bind(first.item.uid)
                .execute(&mut *tx)
                .await?;
                if ended.rows_affected() == 1 {
                    record(&mut tx, project.at(), "goal_measured", "server", result).await?;
                }
                tx.commit().await?;
            }
            continue;
        }
        let answers = samples
            .iter()
            .map(|(eval, open)| Some((eval["expected"].as_str()?, answer(open, eval)?)));
        let answers: Option<Vec<_>> = answers.collect();
        let whole = eval["of"].as_u64() == Some(samples.len() as u64);
        let trial = eval["brief"].is_string();
        let ready = trial || whole && !samples.iter().any(|(_, open)| unnamed(open));
        let Some(answers) = answers.filter(|_| ready) else {
            continue;
        };
        let runs = samples.iter().flat_map(|(_, open)| &open.case.runs);
        let models: BTreeSet<_> = runs
            .filter_map(|run| run.evidence["model"].as_str())
            .collect();
        let model = models.first().filter(|_| models.len() == 1);
        let good = |by: &str| GOOD.contains(&by);
        let count = |rule: &dyn Fn(bool, Option<bool>) -> bool| {
            let counted = answers.iter();
            let counted = counted.filter(|(told, said)| rule(good(told), said.map(good)));
            counted.count()
        };
        let agreed = answers.iter().filter(|(told, said)| *said == Some(told));
        let mut result = json!({
            "judge": eval["judge"], "stage": eval["stage"], "candidate": eval["candidate"],
            "model": model, "samples": answers.len(),
            "agreement": agreed.count() as f64 / answers.len() as f64,
            "bad": count(&|told, _| !told),
            "false_pass": count(&|told, said| !told && said == Some(true)),
            "false_fail": count(&|told, said| told && said == Some(false)),
            "unanswered": count(&|_, said| said.is_none()) + usize::from(!whole),
        });
        let mut tx = pool.begin().await?;
        let ended = sqlx::query(
            "UPDATE project_items SET status = 'done' WHERE eval->>'batch' = $1 AND status NOT IN ('done','cancelled')",
        );
        let ended = ended.bind(eval["batch"].as_str()).execute(&mut *tx).await?;
        if ended.rows_affected() > 0 {
            let kind = if trial { "rule_evaluated" } else { EVALUATED };
            if trial {
                result["batch"] = eval["batch"].clone();
            }
            record(&mut tx, first.project.at(), kind, "server", result).await?;
        }
        tx.commit().await?;
    }
    Ok(())
}

pub async fn trusted(
    pool: &PgPool,
    min_samples: u32,
    min_agreement: f64,
    max_false_pass: f64,
) -> Result<BTreeSet<String>> {
    let judges: Vec<String> = sqlx::query_scalar(
        "SELECT judge FROM (
             SELECT DISTINCT ON (payload->>'judge') payload->>'judge' AS judge, payload AS p
             FROM project_events WHERE kind = 'judge_evaluated'
             ORDER BY payload->>'judge', seq DESC) latest
         WHERE (p->>'samples')::INT >= $1 AND (p->>'agreement')::FLOAT8 >= $2
           AND (p->>'bad')::INT >= $3
           AND (p->>'false_pass')::FLOAT8 <= $4 * (p->>'bad')::FLOAT8
           AND (p->'candidate'->>'agent' IS NULL OR p->>'model' IS NOT DISTINCT FROM (
               SELECT r.evidence->>'model' FROM stage_runs r
               WHERE r.executor->>'agent' = p->'candidate'->>'agent'
                 AND r.executor->>'provider' = p->'candidate'->>'provider'
                 AND r.evidence ? 'model'
               ORDER BY r.started_at DESC NULLS LAST LIMIT 1))",
    )
    .bind(min_samples as i32)
    .bind(min_agreement)
    .bind(BAD_SAMPLES)
    .bind(max_false_pass)
    .fetch_all(pool)
    .await?;
    Ok(judges.into_iter().collect())
}

#[derive(Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
pub struct ProjectEvalReportResponse {
    evals: Vec<events::Event>,
    overruled: Vec<ProjectEvalOverride>,
}

#[derive(Serialize, sqlx::FromRow)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
struct ProjectEvalOverride {
    stage: String,
    accepted: i64,
    redone: i64,
    missed: i64,
}

const JUDGED: &str = "WITH RECURSIVE judged AS (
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

pub async fn report(pool: &PgPool, project: &str) -> Result<ProjectEvalReportResponse> {
    let evals = events::list(pool, project, Some(EVALUATED), 0).await?;
    let sql = format!("{JUDGED}
         SELECT j.stage_id AS stage,
             COUNT(*) FILTER (WHERE j.outcome = 'failed' AND j.accepted_by <> j.made) AS accepted,
             (SELECT COUNT(DISTINCT r.item_uid) FROM redone r WHERE r.stage_id = j.stage_id) AS redone,
             COUNT(DISTINCT j.made) FILTER (WHERE j.id IN (SELECT id FROM later WHERE class <> 'conflict')) AS missed
         FROM judged j GROUP BY j.stage_id ORDER BY j.stage_id");
    let query = sqlx::query_as(sqlx::AssertSqlSafe(sql));
    let overruled = query.bind(project).fetch_all(pool).await?;
    Ok(ProjectEvalReportResponse { evals, overruled })
}

const FINDINGS: &str = "attempts AS (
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
                    SELECT 1 FROM decision_requests q JOIN decision_publications p USING(request_id)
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

pub async fn trial(
    db: &mut PgConnection,
    project: &str,
    revision: i64,
) -> Result<Option<(Value, i64, bool)>> {
    let active = sqlx::query_scalar::<_, Value>(
        "SELECT payload FROM project_events e WHERE project_id=$1 AND kind='rule_trial'
         AND payload->'revision'=to_jsonb($2::bigint) AND NOT EXISTS (
             SELECT 1 FROM project_events d WHERE d.project_id=$1 AND d.kind='rule_declined'
             AND d.payload->'trial'=e.payload->'trial') ORDER BY seq DESC LIMIT 1",
    )
    .bind(project)
    .bind(revision)
    .fetch_optional(&mut *db)
    .await?;
    let Some(trial) = active else { return Ok(None) };
    let sql = format!("{JUDGED}, {FINDINGS}, tested AS (
        SELECT m.item_uid, m.pipeline_revision_id, m.outcome, m.revoked_at, i.status, i.pinned_spec
        FROM stage_runs m JOIN project_items i ON i.uid=m.item_uid
        WHERE i.project_id=$1 AND i.eval IS NULL AND m.kind='work' AND m.stage_id=$3::jsonb->>'stage'
          AND m.evidence->'brief_trial'->'trial'=$3->'trial' AND i.pipeline_revision_id=m.pipeline_revision_id)
        SELECT count(DISTINCT t.item_uid), EXISTS (
            SELECT 1 FROM findings f JOIN tested m USING(item_uid)
            WHERE f.kind='failed' AND f.stage=$3->'target'->>'stage'
              AND f.criterion IS NOT DISTINCT FROM $3->'target'->>'criterion'
              AND f.sentence IS NOT DISTINCT FROM $3->'target'->>'sentence')
        FROM tested t JOIN stage_runs r USING(item_uid,pipeline_revision_id)
        WHERE t.status IN ('running','done') AND t.outcome='passed' AND t.revoked_at IS NULL
          AND r.kind='work' AND r.stage_id=$3->'target'->>'stage' AND r.outcome='passed' AND r.revoked_at IS NULL
          AND ($3->'target'->>'sentence' IS NULL OR t.pinned_spec->'acceptance' @> jsonb_build_array(
              jsonb_build_object('id',$3->'target'->'criterion','text',$3->'target'->'sentence')))");
    let (count, failed) = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(project)
        .bind(revision)
        .bind(&trial)
        .fetch_one(db)
        .await?;
    Ok(Some((trial, count, failed)))
}

pub async fn review(db: &mut PgConnection, p: &super::Project) -> Result<Option<Value>> {
    let sql = format!("{JUDGED}, {FINDINGS},
        history AS (SELECT * FROM project_events WHERE project_id=$1 AND kind='rule_review'),
        finished AS (SELECT max(seq) AS done FROM project_events WHERE project_id=$1 AND kind='project_done'
            AND seq > coalesce((SELECT max(seq) FROM history),0)),
        grouped AS (
            SELECT stage,kind,criterion,sentence,jsonb_agg(DISTINCT jsonb_strip_nulls(jsonb_build_object(
                'item',item,'id',id,'criteria',report->'criteria','measures',report->'measures',
                'question',question,'choice',choice,'candidates',report->'candidates',
                'reason',report->'reason','why',coalesce(reasons,question#>>'{{}}',report->>'reason')))) AS runs
            FROM findings GROUP BY stage,kind,criterion,sentence
            HAVING count(DISTINCT id)>=2 OR (SELECT done FROM finished) IS NOT NULL
        )
        SELECT jsonb_build_object('previous',(SELECT max(seq) FROM history),'done',done,'revision',$2,'groups',groups)
        FROM finished CROSS JOIN LATERAL (
            SELECT jsonb_agg(g) AS groups FROM grouped g WHERE NOT EXISTS (
                SELECT 1 FROM history h, jsonb_array_elements(h.payload->'groups') past
                WHERE h.payload->'revision'=to_jsonb($2::bigint) AND past-'runs'=to_jsonb(g)-'runs'
                  AND (g.kind<>'failed' OR g.runs->1 IS NULL OR past->'runs'->1 IS NOT NULL))
        ) fresh WHERE groups IS NOT NULL");
    let query = sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(&p.id);
    Ok(query.bind(p.pipeline_revision).fetch_optional(db).await?)
}

fn measured(mut row: Value, number: Value, error: Option<&str>) -> Value {
    let goal = &row["goal"];
    let met = crate::domain::pipeline::goal_met(goal, &number);
    if let (Some(before), Some(now), Some(target)) = (
        row["previous"].as_f64(),
        number.as_f64(),
        goal["value"].as_f64(),
    ) && (now - target).abs() < (before - target).abs()
    {
        row["more"] = json!(0);
    }
    row["measured"] = number;
    row["met"] = json!(met);
    row["error"] = json!(error);
    row["phase"] = json!(if met == Some(true) && row["done"] != 0 {
        "met"
    } else {
        "owner"
    });
    row
}

fn measurement(open: &Open, state: &Value) -> Option<Value> {
    let goal = &state["goal"];
    let stage = goal["stage"]
        .as_str()
        .and_then(|id| open.case.definition.stage(id));
    let tool = stage
        .and_then(Stage::tool)
        .and_then(|by| open.case.tools.get(&by.tool));
    let available = tool.is_some_and(|by| {
        by.paid.is_none() && by.measures.iter().any(|m| goal["measure"] == m.as_str())
    });
    if !available && !open.case.runs.iter().any(Run::open) {
        return Some(measured(
            state.clone(),
            Value::Null,
            Some("등록된 무료 측정 도구가 없어요."),
        ));
    }
    let mut tools = open
        .case
        .runs
        .iter()
        .filter(|r| matches!(r.executor, Executor::Tool(_)) && r.kind == Kind::Work);
    let errors = tools.clone().filter(|r| r.ended(Outcome::Errored)).count();
    let last = tools.next_back()?;
    if last.open() {
        return None;
    }
    let mut row = state.clone();
    row["run"] = json!(last.id);
    if matches!(last.outcome, Some(Outcome::Passed | Outcome::Failed)) {
        let name = row["goal"]["measure"].as_str()?;
        let value = last.verdict.as_ref()?.report["measures"][name].clone();
        return Some(measured(row, value, None));
    }
    let error = last.evidence["error"]
        .as_str()
        .unwrap_or("도구가 목표 숫자를 재지 못했어요.");
    (errors >= TRIES).then(|| measured(row, Value::Null, Some(error)))
}

async fn goal_sample(db: &mut PgConnection, project: &Project, row: &Value) -> Result<Sample> {
    let (item, reports) = if row["done"] == 0 {
        (
            ItemInput {
                title: project.name.clone(),
                ..Default::default()
            },
            row["goal"]["reports"].clone(),
        )
    } else {
        let (spec,reports): (Value,Value) = sqlx::query_as(
            "SELECT COALESCE(i.pinned_spec,jsonb_build_object('body',i.body,'acceptance',i.acceptance,
                    'input',i.input,'skip',i.skip)) || jsonb_build_object('title',i.title,'repo',i.repo,'level',i.level),
                COALESCE((SELECT jsonb_object_agg(r.stage_id, r.verdict->'report' ORDER BY r.settled_at,r.attempt)
                    FROM stage_runs r WHERE r.item_uid=i.uid AND r.kind='work' AND r.revoked_at IS NULL
                        AND r.outcome='passed' AND r.verdict->'report' IS NOT NULL),'{}'::jsonb)
             FROM project_events e JOIN project_items i ON i.uid=e.item_uid
             WHERE e.project_id=$1 AND e.seq=$2 AND i.eval IS NULL")
            .bind(&project.id).bind(row["done"].as_i64()).fetch_one(db).await?;
        let item = serde_json::from_value(spec)
            .map_err(|_| invalid("sample_incomplete", "마지막 일감의 입력을 읽지 못했어요."))?;
        (item, reports)
    };
    let reports = serde_json::from_value(reports)
        .map_err(|_| invalid("sample_incomplete", "재는 데 필요한 산출물이 없어요."))?;
    Ok(Sample {
        item,
        reports,
        expected: String::new(),
        stuck: None,
        proof: Proof::default(),
    })
}

pub async fn measure(
    db: &mut PgConnection,
    spaces: &Workspaces,
    p: &Project,
    mut row: Value,
) -> Result<()> {
    if row["done"] == 0 && row["goal"]["reports"].is_null() {
        row["phase"] = json!("owner");
        return record(db, p.at(), "goal_started", "server", row).await;
    }
    let mut tx = db.begin().await?;
    let queued = async {
        let definition = p.definition(&mut tx).await?;
        p.check_goals(spaces, &definition)?;
        let sample = goal_sample(&mut tx, p, &row).await?;
        let stage = row["goal"]["stage"].as_str().unwrap_or_default().to_owned();
        let args = (stage, None, vec![sample], Some(row.clone()));
        enqueue(&mut tx, spaces, p, args, "server", "", None).await
    }
    .await;
    match queued {
        Ok(_) => Ok(tx.commit().await?),
        Err(error) if error.cause == super::Cause::Invalid => {
            tx.rollback().await?;
            let result = measured(
                row,
                Value::Null,
                Some("재는 데 필요한 산출물이나 도구가 없어요."),
            );
            record(db, p.at(), "goal_measured", "server", result).await
        }
        Err(error) => Err(error),
    }
}
