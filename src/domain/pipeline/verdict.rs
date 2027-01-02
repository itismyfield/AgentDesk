use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::board::Case;
use super::definition::{
    Criteria, DEFAULT_CLASS, Gate, Judge, Maker, Op, OutputKind, Part, Stage, digest, elements,
};
use super::run::{Artifact, Draft, Failure, Outcome, Run};
use crate::domain::decision_options::AskOption;

const MAX_DATA_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Status {
    Ok,
    Failed,
    Pending,
    Exception,
    NeedsDecision,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Report {
    pub status: Status,
    #[serde(default)]
    pub screen_check: Value,
    #[serde(default)]
    pub screen_results: Value,
    #[serde(default)]
    pub outputs: BTreeMap<String, Value>,
    pub candidates: Option<Candidates>,
    #[serde(default)]
    pub measures: BTreeMap<String, Value>,
    #[serde(default)]
    pub criteria: Vec<Finding>,
    #[serde(default)]
    pub failures: Vec<Failure>,
    pub pick: Option<String>,
    #[serde(default)]
    pub stage: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub reason: String,
    pub cost_usd: Option<f64>,
    pub check_after_s: Option<u32>,
    pub started: Option<bool>,
    pub handle: Option<Value>,
    #[serde(default)]
    pub question: String,
    pub owner_device: Option<bool>,
    #[serde(default)]
    pub options: Vec<AskOption>,
    #[serde(default, rename = "risk_tier", deserialize_with = "known_risk_tier")]
    _risk_tier: (),
}

fn known_risk_tier<'de, D: serde::Deserializer<'de>>(de: D) -> Result<(), D::Error> {
    match String::deserialize(de)?.as_str() {
        "risk-low" | "risk-mid" => Ok(()),
        _ => Err(serde::de::Error::custom(
            "risk_tier must be risk-low or risk-mid",
        )),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CiFailureEvidence {
    complete: bool,
    repo: String,
    observations: Vec<CiObservation>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CiObservation {
    test: String,
    repo: String,
    failed_at: DateTime<Utc>,
    run_id: String,
    source: CiSource,
    item_uid: Option<Uuid>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CiSource {
    Main,
    Item,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum Candidates {
    Made(Vec<Made>),
    Judged(BTreeMap<String, Marks>),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Made {
    pub outputs: BTreeMap<String, Value>,
    pub preview: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Marks {
    pub measures: BTreeMap<String, Value>,
    pub criteria: Vec<Finding>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Finding {
    pub id: String,
    pub pass: bool,
    #[serde(default)]
    pub reason: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Refusal {
    pub code: &'static str,
    pub detail: String,
}

impl Refusal {
    pub fn new(code: &'static str, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        Self { code, detail }
    }

    fn named<'a>(code: &'static str, names: impl IntoIterator<Item = &'a String>) -> Self {
        let names: Vec<_> = names.into_iter().map(String::as_str).collect();
        Self::new(code, names.join(", "))
    }
}

pub fn goal_met(goal: &Value, measured: &Value) -> Option<bool> {
    let gate = Gate {
        measure: goal["measure"].as_str()?.to_owned(),
        op: serde_json::from_value(goal["op"].clone()).ok()?,
        value: goal["value"].clone(),
    };
    measured.as_f64()?;
    Some(gate.missed(measured).is_none())
}

impl Gate {
    fn missed(&self, measured: &Value) -> Option<String> {
        let numbers = measured.as_f64().zip(self.value.as_f64());
        let holds = |rule: fn(&f64, &f64) -> bool| numbers.is_some_and(|(a, b)| rule(&a, &b));
        let (op, met) = match self.op {
            Op::AtLeast => (">=", holds(f64::ge)),
            Op::AtMost => ("<=", holds(f64::le)),
            Op::Equal => ("==", holds(f64::eq) || *measured == self.value),
        };
        let (name, line) = (&self.measure, &self.value);
        (!met).then(|| format!("{name} {measured} (합격선 {op} {line})"))
    }
}

impl Case {
    pub(super) fn read(
        &self,
        run: &mut Run,
        report: &Report,
        screen_missed: Vec<String>,
    ) -> Result<Outcome, Refusal> {
        let Some(stage) = self.definition.stage(&run.stage_id) else {
            return Ok(Outcome::Superseded);
        };
        let ok = report.status == Status::Ok;
        let mut missed = match &stage.part {
            Part::Maker(maker) if ok => {
                run.outputs = Some(self.drafts(stage, maker, report)?);
                Vec::new()
            }
            Part::Judge(judge) if ok || judge.criteria.is_some() => {
                self.judge(stage, judge, run, report)?
            }
            _ => vec![report.reason.clone()],
        };
        missed.extend(screen_missed);
        if !missed.is_empty() {
            let mut failures = report.failures.clone();
            let ci = stage.tool().is_some_and(|by| by.tool == "ci_status")
                && stage.on_fail.get("common") == Some(&stage.id);
            if ci {
                let common = self.common_ci_retry(stage, run, report, &failures);
                for failure in failures
                    .iter_mut()
                    .filter(|by| matches!(by.class.as_str(), "" | "common" | DEFAULT_CLASS))
                {
                    failure.class = if common { "common" } else { DEFAULT_CLASS }.to_owned();
                }
            }
            run.failures = Some(self.failures(stage, run, &failures, &missed)?);
            return Ok(Outcome::Failed);
        }
        if !ok || !report.failures.is_empty() {
            return Err(Refusal::new("failures_without_miss", &stage.id));
        }
        Ok(Outcome::Passed)
    }

    fn common_ci_retry(
        &self,
        stage: &Stage,
        run: &Run,
        report: &Report,
        failures: &[Failure],
    ) -> bool {
        let measures = &report.measures;
        let failed = measures
            .get("required_failed")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if report.status != Status::Ok
            || failed == 0
            || failures.is_empty()
            || failures.iter().any(|by| {
                !matches!(by.class.as_str(), "" | "common" | DEFAULT_CLASS) || by.tests.is_empty()
            })
            || !stage.judge().is_some_and(|judge| {
                judge.pass.iter().all(|gate| {
                    gate.measure == "required_failed"
                        || measures
                            .get(&gate.measure)
                            .is_some_and(|value| gate.missed(value).is_none())
                })
            })
            || self.runs.iter().any(|old| {
                old.beside(run)
                    && old.input_digest == run.input_digest
                    && old.ended(Outcome::Failed)
                    && old.failures.iter().flatten().any(|by| by.class == "common")
            })
        {
            return false;
        }
        let evidence = measures
            .get("ci_failure_evidence")
            .and_then(|value| serde_json::from_value::<CiFailureEvidence>(value.clone()).ok());
        let Some(evidence) = evidence.filter(|by| by.complete && !by.repo.trim().is_empty()) else {
            return false;
        };
        let known: BTreeSet<_> = evidence
            .observations
            .iter()
            .filter(|by| {
                let recent =
                    by.failed_at <= self.now && by.failed_at >= self.now - Duration::hours(24);
                let other = match by.source {
                    CiSource::Main => by.item_uid.is_none(),
                    CiSource::Item => by
                        .item_uid
                        .is_some_and(|id| !id.is_nil() && id != self.item_uid),
                };
                recent
                    && other
                    && by.repo.eq_ignore_ascii_case(&evidence.repo)
                    && !by.run_id.trim().is_empty()
                    && !by.test.trim().is_empty()
            })
            .map(|by| by.test.as_str())
            .collect();
        failures
            .iter()
            .flat_map(|by| &by.tests)
            .all(|name| known.contains(name.as_str()))
    }

    pub(super) fn drafts(
        &self,
        stage: &Stage,
        maker: &Maker,
        report: &Report,
    ) -> Result<Vec<Draft>, Refusal> {
        let single = [Made {
            outputs: report.outputs.clone(),
            preview: None,
        }];
        let most = stage.drafts();
        let made = match &report.candidates {
            Some(Candidates::Made(made)) if most > 1 => made,
            None if most == 1 => &single[..],
            _ => &[],
        };
        if !(1..=most).contains(&made.len()) {
            return Err(Refusal::new("candidates_mismatch", format!("1 to {most}")));
        }
        let mut drafts = Vec::new();
        for made in made {
            if !made.outputs.keys().eq(maker.outputs.keys()) {
                return Err(Refusal::named("outputs_mismatch", maker.outputs.keys()));
            }
            let mut outputs = BTreeMap::new();
            for ((name, given), kind) in made.outputs.iter().zip(maker.outputs.values()) {
                outputs.insert(name.clone(), self.artifact(stage, name, *kind, given)?);
            }
            let hash = outputs.values().next().map_or("", |first| &first.hash);
            let hash = hash.trim_start_matches("sha256:");
            drafts.push(Draft {
                name: hash.chars().take(8).collect(),
                outputs,
                preview: made.preview.clone(),
            });
        }
        drafts.sort_by(|left, right| left.name.cmp(&right.name));
        drafts.dedup_by(|left, right| left.outputs == right.outputs);
        if drafts.windows(2).any(|pair| pair[0].name == pair[1].name) {
            return Err(Refusal::new("candidates_mismatch", "ambiguous draft name"));
        }
        Ok(drafts)
    }

    fn artifact(
        &self,
        stage: &Stage,
        name: &str,
        kind: OutputKind,
        given: &Value,
    ) -> Result<Artifact, Refusal> {
        let hex = |hash: &str, size: usize| {
            let digit = |b| matches!(b, b'0'..=b'9' | b'a'..=b'f');
            hash.len() == size && hash.bytes().all(digit)
        };
        let text = given.as_str().unwrap_or_default();
        let file = text.strip_prefix("sha256:");
        let (valid, hash) = match kind {
            OutputKind::Commit => (hex(text, 40), text.to_owned()),
            OutputKind::File => (file.is_some_and(|hash| hex(hash, 64)), text.to_owned()),
            OutputKind::Data => {
                let address = Some(format!("{}.{name}", stage.id));
                let spread = |by: &Stage| by.maker().is_some_and(|by| by.each == address);
                let mut stages = self.definition.stages.iter().filter(|by| spread(by));
                let listed = stages.any(|by| !self.outside_level(by));
                let sized = given.to_string().len() <= MAX_DATA_BYTES;
                let valid = sized && (!listed || elements(given).is_some());
                (valid, format!("sha256:{}", digest(given)))
            }
        };
        if !valid {
            return Err(Refusal::new("output_invalid", name));
        }
        let value = (kind == OutputKind::Data).then(|| given.clone());
        Ok(Artifact { kind, hash, value })
    }

    fn judge(
        &self,
        stage: &Stage,
        judge: &Judge,
        run: &mut Run,
        report: &Report,
    ) -> Result<Vec<String>, Refusal> {
        let names = &run.input.candidates;
        let several = self.definition.by_draft(stage);
        let whole = (&report.measures, &report.criteria);
        let marks: Vec<_> = match &report.candidates {
            Some(Candidates::Judged(marks)) if several && marks.keys().eq(names) => {
                let marks = marks.values();
                marks.map(|by| (&by.measures, &by.criteria)).collect()
            }
            None if !several => vec![whole],
            _ => return Err(Refusal::named("candidates_mismatch", names)),
        };
        let verdict = run.verdict.get_or_insert_default();
        let mut reasons = Vec::new();
        for (name, (measures, findings)) in names.iter().zip(marks) {
            let missed = self.missed(judge, measures, findings)?;
            let score = judge.pass.len() + findings.len() - missed.len();
            verdict.scores.insert(name.clone(), score);
            if missed.is_empty() {
                verdict.passing.push(name.clone());
            }
            let draft = several.then(|| format!("시안 {name}: "));
            let draft = draft.unwrap_or_default();
            reasons.extend(missed.iter().map(|reason| format!("{draft}{reason}")));
        }
        let passing = &verdict.passing;
        if passing.is_empty() {
            return Ok(reasons);
        }
        if several && judge.criteria.is_some() {
            let picked = report.pick.as_ref().filter(|pick| passing.contains(pick));
            let picked = picked.filter(|_| !report.reason.trim().is_empty());
            let rule = "pick_needs_passing_candidate_and_reason";
            let picked = picked.ok_or_else(|| Refusal::named(rule, passing))?;
            run.picked = Some(picked.clone());
        }
        Ok(Vec::new())
    }

    fn missed(
        &self,
        judge: &Judge,
        measures: &BTreeMap<String, Value>,
        findings: &[Finding],
    ) -> Result<Vec<String>, Refusal> {
        let mut missed = Vec::new();
        for gate in &judge.pass {
            let measured = measures.get(&gate.measure);
            let measured = measured.ok_or_else(|| Refusal::new("measure_missing", &gate.measure));
            missed.extend(gate.missed(measured?));
        }
        let wanted = match &judge.criteria {
            Some(Criteria::Listed(listed)) => listed,
            Some(Criteria::Acceptance) => &self.spec.acceptance,
            None => &Vec::new(),
        };
        let wanted: BTreeSet<_> = wanted.iter().map(|criterion| &criterion.id).collect();
        let given: BTreeSet<_> = findings.iter().map(|finding| &finding.id).collect();
        if given != wanted || findings.len() > wanted.len() {
            return Err(Refusal::named("criteria_mismatch", wanted));
        }
        for finding in findings.iter().filter(|finding| !finding.pass) {
            if finding.reason.trim().is_empty() {
                return Err(Refusal::new("reason_missing", &finding.id));
            }
            missed.push(format!("{}: {}", finding.id, finding.reason));
        }
        Ok(missed)
    }

    pub(super) fn failures(
        &self,
        stage: &Stage,
        run: &Run,
        given: &[Failure],
        reasons: &[String],
    ) -> Result<Vec<Failure>, Refusal> {
        let mut failures = given.to_vec();
        if failures.is_empty() {
            failures.push(Failure::default());
        }
        for failure in &mut failures {
            if failure.class.is_empty() {
                failure.class = DEFAULT_CLASS.to_owned();
            }
            let Some(target) = stage.on_fail.get(&failure.class) else {
                return Err(Refusal::named("class_unknown", stage.on_fail.keys()));
            };
            let listed = self.definition.listed(stage, target);
            let seen = self.ancestors(&run.input).into_iter();
            let seen = seen.map(|index| &self.runs[index]);
            let seen = seen.filter(|seen| listed && seen.stage_id == *target);
            let allowed: BTreeSet<_> = seen.map(|seen| &seen.instance_key).collect();
            let known = failure.keys.iter().all(|key| allowed.contains(key));
            if !known || failure.keys.is_empty() == listed {
                return Err(Refusal::named("keys_invalid", allowed));
            }
            if failure.reasons.is_empty() {
                failure.reasons = reasons.to_vec();
            }
            if failure.reasons.iter().all(|by| by.trim().is_empty()) {
                return Err(Refusal::new("reason_missing", &failure.class));
            }
            failure.from = Some(run.id);
        }
        Ok(failures)
    }
}
