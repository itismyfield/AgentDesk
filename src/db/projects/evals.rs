use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::events::record;
use super::items::{self, Item};
use super::runs::{self, Open};
use super::{Workspaces, invalid, lock, pipelines};
use crate::config::JudgeEval;
use crate::domain::pipeline::{Candidate, Executor, ItemStatus, Kind, Outcome, Run, Spec, Stage};
use crate::error::AppResult;

const EVALUATED: &str = "judge_evaluated";
const TRIES: usize = 4;
const BAD_SAMPLES: i32 = 5;
const SETTLED_DAYS: i64 = 7;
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
    pub title: String,
    #[serde(default)]
    pub spec: Spec,
    #[serde(default)]
    pub outputs: BTreeMap<String, Value>,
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
    fn holds(&self) -> bool {
        let settled = Utc::now() - Duration::days(SETTLED_DAYS);
        let quiet = !self.reopened && self.follow_ups.is_empty();
        self.judged_by.is_some() || quiet && self.closed_at.is_some_and(|at| at <= settled)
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
    input: &EvalInput,
    actor: &str,
) -> AppResult<Uuid> {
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
    let batch = Uuid::new_v4();
    for (index, sample) in input.samples.iter().enumerate() {
        let known = answers.contains(&&*sample.expected);
        let proven = sample.expected != "pass" || sample.proof.holds();
        if !known || !proven || sample.stuck.is_some() != (role == "triage") {
            let rule = "통과 표본은 닫은 지 7일이 지나고 다시 열리거나 이어진 이슈가 없거나 사람이 판정한 것이어야 합니다.";
            return Err(invalid("sample_invalid", rule).with_context("sample", index));
        }
        let item = Item {
            uid: Uuid::new_v4(),
            project_id: project.id.clone(),
            id: format!("eval-{}-{index}", &batch.simple().to_string()[..8]),
            title: sample.title.clone(),
            spec: sample.spec.clone(),
            repo: project.repo.clone(),
            status: ItemStatus::Running,
            pipeline_revision_id: Some(revision.id),
            pinned_spec: Some(sample.spec.clone()),
            revision: 1,
            ..Item::default()
        };
        items::insert(&mut tx, &item).await?;
        let mut open = runs::open(&mut tx, item.uid, true, workspaces).await?;
        let key = open
            .case
            .rehearse(&input.stage, &sample.outputs, sample.stuck.as_deref());
        let key = key.map_err(|refused| {
            let refused = invalid(refused.code, refused.detail);
            refused.with_context("sample", index)
        })?;
        let eval = json!({
            "batch": batch, "of": input.samples.len(), "stage": input.stage, "key": key,
            "candidate": input.candidate, "judge": gate, "expected": sample.expected,
        });
        sqlx::query("UPDATE project_items SET eval = $2 WHERE uid = $1")
            .bind(item.uid)
            .bind(eval)
            .execute(&mut *tx)
            .await?;
        runs::store(&mut tx, &[], &open.case.runs.iter().collect::<Vec<_>>()).await?;
    }
    let asked = json!({"batch": batch, "stage": input.stage, "samples": input.samples.len()});
    record(&mut tx, project.at(), "eval_asked", actor, asked).await?;
    tx.commit().await?;
    Ok(batch)
}

fn answer(open: &Open) -> Option<Option<&str>> {
    let mut errors = 0;
    let asked = |run: &&Run| run.agent().is_some() || run.kind == Kind::Triage;
    for run in open.case.runs.iter().filter(asked) {
        match run.outcome {
            _ if run.executor == Executor::Decision => return Some(Some("ask_human")),
            Some(Outcome::Passed) => return Some(Some("pass")),
            Some(Outcome::Failed) => return Some(Some("fail")),
            Some(Outcome::NeedsDecision) => return Some(None),
            Some(Outcome::Granted) => return Some(run.verdict.as_ref()?.choice.as_deref()),
            Some(Outcome::Errored) => errors += 1,
            _ => {}
        }
    }
    (errors >= TRIES).then_some(None)
}

pub fn unasked(open: &Open) -> Option<(&str, &str)> {
    let eval = open.item.eval.as_ref()?;
    let busy = open.case.runs.iter().any(Run::open);
    let place = eval["stage"].as_str().zip(eval["key"].as_str());
    place.filter(|_| !busy && answer(open).is_none())
}

pub async fn conclude(pool: &PgPool, opened: &[Open]) -> AppResult<()> {
    let mut batches: BTreeMap<&str, Vec<(&Value, &Open)>> = BTreeMap::new();
    for open in opened {
        let eval = open.item.eval.as_ref();
        if let Some((batch, eval)) = eval.and_then(|eval| Some((eval["batch"].as_str()?, eval))) {
            batches.entry(batch).or_default().push((eval, open));
        }
    }
    for samples in batches.into_values() {
        let (eval, first) = samples[0];
        let answers = samples
            .iter()
            .map(|(eval, open)| Some((eval["expected"].as_str()?, answer(open)?)));
        let answers: Option<Vec<_>> = answers.collect();
        let whole = eval["of"].as_u64() == Some(samples.len() as u64);
        let Some(answers) = answers.filter(|_| whole) else {
            continue;
        };
        let count = |rule: &dyn Fn(bool, Option<&str>, &str) -> bool| {
            let good = |by: &str| GOOD.contains(&by);
            let counted = answers
                .iter()
                .filter(|(told, said)| rule(good(told), *said, told));
            counted.count()
        };
        let good = |said: Option<&str>| said.map(|by| GOOD.contains(&by));
        let agreed = count(&|_, said, told| said == Some(told));
        let result = json!({
            "judge": eval["judge"], "stage": eval["stage"], "candidate": eval["candidate"],
            "samples": answers.len(), "agreement": agreed as f64 / answers.len() as f64,
            "bad": count(&|told, _, _| !told),
            "false_pass": count(&|told, said, _| !told && good(said) == Some(true)),
            "false_fail": count(&|told, said, _| told && good(said) == Some(false)),
            "unanswered": count(&|_, said, _| said.is_none()),
        });
        let mut tx = pool.begin().await?;
        let ended = sqlx::query(
            "UPDATE project_items SET status = 'done' WHERE eval->>'batch' = $1 AND status <> 'done'",
        );
        let ended = ended.bind(eval["batch"].as_str()).execute(&mut *tx).await?;
        if ended.rows_affected() > 0 {
            record(&mut tx, first.project.at(), EVALUATED, "server", result).await?;
        }
        tx.commit().await?;
    }
    Ok(())
}

pub async fn trusted(pool: &PgPool, rule: &JudgeEval) -> AppResult<BTreeSet<String>> {
    let judges: Vec<String> = sqlx::query_scalar(
        "SELECT judge FROM (
             SELECT DISTINCT ON (payload->>'judge') payload->>'judge' AS judge, payload AS p
             FROM project_events WHERE kind = $1 ORDER BY payload->>'judge', seq DESC) latest
         WHERE (p->>'samples')::INT >= $2 AND (p->>'agreement')::FLOAT8 >= $3
           AND (p->>'bad')::INT >= $4
           AND (p->>'false_pass')::FLOAT8 <= $5 * (p->>'bad')::FLOAT8",
    )
    .bind(EVALUATED)
    .bind(rule.min_samples as i32)
    .bind(rule.min_agreement)
    .bind(BAD_SAMPLES)
    .bind(rule.max_false_pass)
    .fetch_all(pool)
    .await?;
    Ok(judges.into_iter().collect())
}
