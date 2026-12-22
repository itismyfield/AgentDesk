use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::definition::{Criteria, Criterion, Definition, Gate, Op, OutputKind, Stage, elements};
use super::{Artifact, Draft, Failure, Kind, Outcome, Run, Spec, Verdict, digest};
use crate::domain::decision_options::AskOption;

const MAX_DATA_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ok,
    Failed,
    Pending,
    Exception,
    NeedsDecision,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub status: Status,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub outputs: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidates: Option<Candidates>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub measures: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub criteria: Vec<Finding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<Failure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pick: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_after_s: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<AskOption>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Candidates {
    Made(Vec<Made>),
    Judged(BTreeMap<String, Marks>),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Made {
    pub outputs: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Marks {
    pub measures: BTreeMap<String, Value>,
    pub criteria: Vec<Finding>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub id: String,
    pub pass: bool,
    #[serde(default)]
    pub reason: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Refusal {
    pub code: &'static str,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keys: Option<Vec<String>>,
}

impl Refusal {
    pub fn new(code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
            keys: None,
        }
    }
}

pub(super) struct Reading {
    pub outcome: Outcome,
    pub outputs: Option<Vec<Draft>>,
    pub picked: Option<String>,
    pub failures: Vec<Failure>,
    pub verdict: Verdict,
}

impl Gate {
    fn meets(&self, measured: &Value) -> bool {
        let numbers = measured.as_f64().zip(self.value.as_f64());
        match self.op {
            Op::AtLeast => numbers.is_some_and(|(measured, line)| measured >= line),
            Op::AtMost => numbers.is_some_and(|(measured, line)| measured <= line),
            Op::Equal => {
                numbers.map_or(*measured == self.value, |(measured, line)| measured == line)
            }
        }
    }
}

pub(super) struct Reader<'a> {
    pub definition: &'a Definition,
    pub stage: &'a Stage,
    pub spec: &'a Spec,
    pub run: &'a Run,
    pub ancestors: BTreeSet<(String, String)>,
}

impl Reader<'_> {
    pub fn read(&self, report: &Report) -> Result<Reading, Refusal> {
        let mut reading = Reading {
            outcome: Outcome::Passed,
            outputs: None,
            picked: None,
            failures: Vec::new(),
            verdict: Verdict::default(),
        };
        if self.run.kind == Kind::Skip {
            let skip = report.measures.get("skip") == Some(&Value::Bool(true));
            if report.status != Status::Ok || !skip {
                reading.outcome = Outcome::NotSkipped;
            }
        } else if report.status == Status::Failed {
            if self.stage.judges.is_some() && self.stage.role().is_some() {
                return Err(Refusal::new("criteria_incomplete", &self.stage.id));
            }
            let reasons = report.reason.iter().cloned().collect();
            reading.failures = self.failures(&report.failures, reasons)?;
        } else if self.stage.judges.is_none() {
            reading.outputs = Some(self.drafts(report)?);
        } else {
            self.judge(report, &mut reading)?;
        }
        if !reading.failures.is_empty() {
            reading.outcome = Outcome::Failed;
        }
        reading.verdict.report = json!(report);
        Ok(reading)
    }

    fn drafts(&self, report: &Report) -> Result<Vec<Draft>, Refusal> {
        let single = [Made {
            outputs: report.outputs.clone(),
            preview: None,
        }];
        let made = match &report.candidates {
            Some(Candidates::Made(made)) if self.stage.candidates > 1 => made.as_slice(),
            None if self.stage.candidates == 1 => &single,
            _ => return Err(Refusal::new("candidates_mismatch", &self.stage.id)),
        };
        if !(1..=self.stage.candidates as usize).contains(&made.len()) {
            return Err(Refusal::new("candidates_mismatch", made.len().to_string()));
        }
        let mut drafts = Vec::new();
        for made in made {
            if !made.outputs.keys().eq(self.stage.outputs.keys()) {
                let named: Vec<_> = self.stage.outputs.keys().cloned().collect();
                return Err(Refusal::new("outputs_mismatch", named.join(", ")));
            }
            let mut outputs = BTreeMap::new();
            for (name, kind) in &self.stage.outputs {
                outputs.insert(
                    name.clone(),
                    self.artifact(name, *kind, &made.outputs[name])?,
                );
            }
            let hash = outputs
                .values()
                .next()
                .map_or("", |artifact| &artifact.hash);
            drafts.push(Draft {
                name: short(hash).to_owned(),
                outputs,
                preview: made.preview.clone(),
            });
        }
        drafts.sort_by(|left, right| left.name.cmp(&right.name));
        drafts.dedup_by(|left, right| left.outputs == right.outputs);
        Ok(drafts)
    }

    fn artifact(&self, name: &str, kind: OutputKind, given: &Value) -> Result<Artifact, Refusal> {
        let hex = |hash: &str, size: usize| {
            hash.len() == size && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        };
        let text = given.as_str();
        let hash = match kind {
            OutputKind::Commit => text.filter(|sha| hex(sha, 40)).map(str::to_owned),
            OutputKind::File => text
                .filter(|hash| {
                    hash.strip_prefix("sha256:")
                        .is_some_and(|hash| hex(hash, 64))
                })
                .map(str::to_owned),
            OutputKind::Data => {
                let address = format!("{}.{name}", self.stage.id);
                let mut stages = self.definition.stages.iter();
                let listed = stages.any(|stage| stage.each.as_ref() == Some(&address));
                let sized = given.to_string().len() <= MAX_DATA_BYTES;
                (sized && (!listed || elements(given).is_some()))
                    .then(|| format!("sha256:{}", digest(given)))
            }
        };
        Ok(Artifact {
            kind,
            hash: hash.ok_or_else(|| Refusal::new("output_invalid", name))?,
            value: (kind == OutputKind::Data).then(|| given.clone()),
        })
    }

    fn judge(&self, report: &Report, reading: &mut Reading) -> Result<(), Refusal> {
        let judged = self.stage.judges.as_deref();
        let several = (judged.and_then(|target| self.definition.stage(target)))
            .is_some_and(|judged| judged.candidates > 1);
        let whole = Marks {
            measures: report.measures.clone(),
            criteria: report.criteria.clone(),
        };
        let mut reasons = Vec::new();
        for name in &self.run.input.candidates {
            let marks = match &report.candidates {
                Some(Candidates::Judged(marks)) if several => marks.get(name),
                None if !several => Some(&whole),
                _ => None,
            };
            let marks = marks.ok_or_else(|| Refusal::new("candidate_missing", name))?;
            let (score, missed) = match self.stage.role() {
                Some(_) => self.criteria(&marks.criteria)?,
                None => self.gates(&marks.measures)?,
            };
            reading.verdict.scores.insert(name.clone(), score);
            if missed.is_empty() {
                reading.verdict.passing.push(name.clone());
            }
            let prefix = if several {
                format!("시안 {name}: ")
            } else {
                String::new()
            };
            reasons.extend(missed.into_iter().map(|reason| format!("{prefix}{reason}")));
        }
        let passing = &reading.verdict.passing;
        if passing.is_empty() {
            reading.failures = self.failures(&report.failures, reasons)?;
            return Ok(());
        }
        if !report.failures.is_empty() {
            return Err(Refusal::new("failures_without_miss", &self.stage.id));
        }
        if several && self.stage.role().is_some() {
            let picked = report.pick.as_ref().filter(|pick| passing.contains(pick));
            let explained = report
                .reason
                .as_ref()
                .is_some_and(|reason| !reason.is_empty());
            let picked = picked.filter(|_| explained);
            let named = || {
                Refusal::new(
                    "pick_needs_passing_candidate_and_reason",
                    passing.join(", "),
                )
            };
            reading.picked = Some(picked.ok_or_else(named)?.clone());
        }
        Ok(())
    }

    fn gates(&self, measures: &BTreeMap<String, Value>) -> Result<(usize, Vec<String>), Refusal> {
        let mut missed = Vec::new();
        for gate in &self.stage.pass {
            let measured = measures.get(&gate.measure);
            let measured =
                measured.ok_or_else(|| Refusal::new("measure_missing", &gate.measure))?;
            if !gate.meets(measured) {
                let line = json!(gate.op);
                let line = line.as_str().unwrap_or_default();
                missed.push(format!(
                    "{} {measured} (합격선 {line} {})",
                    gate.measure, gate.value
                ));
            }
        }
        Ok((self.stage.pass.len() - missed.len(), missed))
    }

    fn criteria(&self, findings: &[Finding]) -> Result<(usize, Vec<String>), Refusal> {
        let wanted: &[Criterion] = match &self.stage.criteria {
            Some(Criteria::Listed(listed)) => listed,
            _ => &self.spec.acceptance,
        };
        let mut missed = Vec::new();
        for criterion in wanted {
            let mut found = findings.iter().filter(|finding| finding.id == criterion.id);
            let (Some(finding), None) = (found.next(), found.next()) else {
                return Err(Refusal::new("criteria_incomplete", &criterion.id));
            };
            if !finding.pass {
                if finding.reason.trim().is_empty() {
                    return Err(Refusal::new("reason_missing", &criterion.id));
                }
                missed.push(format!("{}: {}", criterion.id, finding.reason));
            }
        }
        if findings.len() != wanted.len() {
            return Err(Refusal::new("criteria_unknown", &self.stage.id));
        }
        Ok((wanted.len() - missed.len(), missed))
    }

    pub fn failures(
        &self,
        given: &[Failure],
        reasons: Vec<String>,
    ) -> Result<Vec<Failure>, Refusal> {
        let mut failures = given.to_vec();
        if failures.is_empty() {
            failures.push(Failure::default());
        }
        for failure in &mut failures {
            let target = self.definition.target(self.stage, &failure.class);
            let target = target.ok_or_else(|| Refusal::new("class_unknown", &failure.class))?;
            let listed = self.definition.listed(self.stage, target);
            let seen = self
                .ancestors
                .iter()
                .filter(|(stage, _)| listed && stage == target);
            let allowed: Vec<String> = seen.map(|(_, key)| key.clone()).collect();
            let known = failure.keys.iter().all(|key| allowed.contains(key));
            if !known || failure.keys.is_empty() == listed {
                return Err(Refusal {
                    code: "keys_invalid",
                    detail: failure.class.clone(),
                    keys: Some(allowed),
                });
            }
            if failure.reasons.is_empty() {
                failure.reasons.clone_from(&reasons);
            }
            if failure
                .reasons
                .iter()
                .all(|reason| reason.trim().is_empty())
            {
                return Err(Refusal::new("reason_missing", &failure.class));
            }
            failure.from = Some(self.run.id);
        }
        Ok(failures)
    }
}

pub(super) fn short(hash: &str) -> &str {
    let hex = hash.strip_prefix("sha256:").unwrap_or(hash);
    hex.get(..8).unwrap_or(hex)
}
