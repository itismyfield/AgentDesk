use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};

use super::board::{Case, Slot};
use super::plan::Step;
use super::run::{Executor, Kind, Outcome, Run, State};
use super::verdict::{Refusal, Report};

const ERRORS_BEFORE_TRIAGE: usize = 4;

impl Case {
    pub fn rehearse(
        &mut self,
        stage: &str,
        made: &BTreeMap<String, Value>,
        stuck: Option<&str>,
    ) -> Result<String, Refusal> {
        loop {
            let board = self.board();
            let ready = |id: &str| {
                let slots = board.slots(id).into_iter().flatten();
                slots.filter(|(_, slot)| slot.input.is_some())
            };
            if let Some((key, slot)) = ready(stage).next() {
                let (kind, outcome, times) = match stuck {
                    Some(_) => (Kind::Work, Outcome::Errored, ERRORS_BEFORE_TRIAGE),
                    None => (Kind::Skip, Outcome::NotSkipped, 1),
                };
                let key = key.clone();
                let mut run = self.settled((stage, &key), slot, kind, outcome);
                run.evidence["error"] = json!(stuck);
                for _ in 0..times {
                    self.runs.push(Run {
                        id: uuid::Uuid::new_v4(),
                        attempt: self.last(stage, &key) + 1,
                        ..run.clone()
                    });
                }
                return Ok(key);
            }
            let mut runs = Vec::new();
            for by in &self.definition.stages {
                for (key, slot) in ready(&by.id).filter(|(_, slot)| slot.made.is_none()) {
                    let mut run = self.settled((&by.id, key), slot, Kind::Work, Outcome::Passed);
                    match (by.maker(), made.get(&by.id)) {
                        (Some(_), None) => continue,
                        (Some(maker), Some(made)) => {
                            let report = match by.drafts() {
                                1 => json!({"status": "ok", "outputs": made}),
                                _ => json!({"status": "ok", "candidates": [{"outputs": made}]}),
                            };
                            let report = Report::deserialize(report);
                            let report = report.map_err(|_| Refusal::new("malformed", &by.id))?;
                            run.outputs = Some(self.drafts(by, maker, &report)?);
                        }
                        (None, _) => {
                            let passing = run.input.candidates.clone();
                            run.verdict.get_or_insert_default().passing = passing;
                        }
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

    fn settled(&self, place: (&str, &str), slot: &Slot, kind: Kind, outcome: Outcome) -> Run {
        let step = Step {
            kind,
            ask: None,
            target: None,
            people: false,
        };
        let input = slot.input.clone().unwrap_or_default();
        let run = self.reserve(place, step, &slot.digest, input, Executor::Decision);
        Run {
            state: State::Settled,
            outcome: Some(outcome),
            settled_at: Some(self.now),
            ..run
        }
    }
}
