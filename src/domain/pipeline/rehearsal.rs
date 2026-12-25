use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};

use super::board::{Case, Slot};
use super::plan::Step;
use super::run::{Executor, Kind, Outcome, Run, State, Verdict};
use super::verdict::{Refusal, Report};

const ERRORS_BEFORE_TRIAGE: usize = 4;

impl Case {
    pub fn rehearse(
        &mut self,
        stage: &str,
        reports: &BTreeMap<String, Value>,
        stuck: Option<&str>,
    ) -> Result<String, Refusal> {
        let (kind, ended, times) = match stuck {
            Some(_) => (Kind::Work, Outcome::Errored, ERRORS_BEFORE_TRIAGE),
            None => (Kind::Skip, Outcome::NotSkipped, 1),
        };
        loop {
            let board = self.board();
            let mut asked = board.slots(stage).into_iter().flatten();
            if let Some((key, slot)) = asked.find(|(_, slot)| slot.input.is_some()) {
                for _ in 0..times {
                    let mut run = self.past((stage, key), slot, kind, ended);
                    run.evidence["error"] = json!(stuck);
                    self.runs.push(run);
                }
                return Ok(key.clone());
            }
            let mut runs = Vec::new();
            for by in &self.definition.stages {
                let report = by.maker().zip(reports.get(&by.id));
                let known = by.maker().is_none() || report.is_some();
                for (key, slot) in board.slots(&by.id).into_iter().flatten() {
                    if !known || slot.input.is_none() || slot.made.is_some() {
                        continue;
                    }
                    let mut run = self.past((&by.id, key), slot, Kind::Work, Outcome::Passed);
                    if let Some((maker, report)) = report {
                        let report = Report::deserialize(report);
                        let report = report.map_err(|_| Refusal::new("malformed", &by.id))?;
                        run.outputs = Some(self.drafts(by, maker, &report)?);
                    }
                    runs.push(run);
                }
            }
            if runs.is_empty() {
                return Err(Refusal::new("sample_incomplete", stage));
            }
            self.runs.extend(runs);
        }
    }

    fn past(&self, place: (&str, &str), slot: &Slot, kind: Kind, ended: Outcome) -> Run {
        let step = Step {
            kind,
            ..Step::default()
        };
        let input = slot.input.clone().unwrap_or_default();
        let passing = input.candidates.clone();
        Run {
            state: State::Settled,
            outcome: Some(ended),
            settled_at: Some(self.now),
            picked: passing.first().cloned(),
            verdict: Some(Verdict {
                passing,
                ..Verdict::default()
            }),
            ..self.reserve(place, step, &slot.digest, input, Executor::Decision)
        }
    }
}
