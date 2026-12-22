use chrono::Duration;
use serde_json::json;
use uuid::Uuid;

use super::definition::{BUDGET_STAGE, ChoiceResult, DEFAULT_CLASS, Stage, Work};
use super::plan::{Case, triage_ask};
use super::verdict::{Reader, Refusal, Report, Status};
use super::{Ask, Executor, Failure, Input, Kind, Outcome, Run, State, Verdict};
use crate::domain::decision_options;

const DEFAULT_CHECK_S: u32 = 60;

impl Case {
    fn index(&self, id: Uuid) -> Result<usize, Refusal> {
        let found = self.runs.iter().position(|run| run.id == id);
        found.ok_or_else(|| Refusal::new("unknown_run", id.to_string()))
    }

    pub(super) fn close(&mut self, index: usize, outcome: Outcome) {
        let run = &mut self.runs[index];
        run.state = State::Settled;
        run.outcome = Some(outcome);
        run.settled_at = Some(self.now);
        run.resource_held = false;
        let id = run.id;
        let mut watchers = self.runs.iter();
        let watcher = watchers.position(|run| run.open() && run.target_run_id == Some(id));
        if let Some(watcher) = watcher {
            self.close(watcher, Outcome::Superseded);
        }
    }

    fn moved_on(&self, run: &Run) -> bool {
        let board = self.board();
        let slot = board.slot(&run.stage_id, &run.instance_key);
        slot.is_some_and(|slot| slot.input.is_some() && slot.digest != run.input_digest)
    }

    pub fn settle(&mut self, id: Uuid, report: &Report) -> Result<bool, Refusal> {
        let index = self.index(id)?;
        let run = &self.runs[index];
        if !run.open() {
            return Ok(false);
        }
        if run.executor == Executor::Decision {
            return Err(Refusal::new("decision_needs_choice", id.to_string()));
        }
        match report.status {
            Status::Pending => self.defer(index, report),
            Status::Exception => {
                let watched = |run: &Run| run.open() && run.target_run_id == Some(id);
                if !self.runs.iter().any(watched) {
                    self.triage(id, None)?;
                }
                self.runs[index].handle = report.handle.clone().or(self.runs[index].handle.take());
            }
            Status::NeedsDecision => {
                let options = decision_options::stored_options(&report.options);
                options.map_err(|code| Refusal::new(code, id.to_string()))?;
                let question = report
                    .question
                    .clone()
                    .filter(|question| !question.is_empty());
                let question = question.ok_or_else(|| Refusal::new("question_missing", ""))?;
                if !decision_options::fits([&question, "", "", ""], &report.options) {
                    return Err(Refusal::new("decision_too_long", ""));
                }
                let (place, digest) = (self.place(index), run.input_digest.clone());
                self.conclude(index, Outcome::NeedsDecision, report);
                if self.runs[index].outcome == Some(Outcome::NeedsDecision) {
                    let ask = Ask {
                        question,
                        options: report.options.clone(),
                        ..Ask::default()
                    };
                    self.ask((&place.0, &place.1), &digest, ask);
                }
            }
            Status::Ok | Status::Failed => {
                let stage = self.definition.stage(&run.stage_id);
                let stage = stage.ok_or_else(|| Refusal::new("unknown_stage", &run.stage_id))?;
                if run.kind == Kind::Triage {
                    self.conclude(index, Outcome::Granted, report);
                    return Ok(true);
                }
                let reading = self.reader(stage, run).read(report)?;
                self.conclude(index, reading.outcome, report);
                let run = &mut self.runs[index];
                run.outputs = reading.outputs;
                run.picked = reading.picked;
                run.failures = (!reading.failures.is_empty()).then_some(reading.failures);
                run.verdict = Some(reading.verdict);
            }
        }
        Ok(true)
    }

    fn reader<'a>(&'a self, stage: &'a Stage, run: &'a Run) -> Reader<'a> {
        Reader {
            definition: &self.definition,
            stage,
            spec: &self.spec,
            run,
            ancestors: (self.ancestors(&run.input).into_iter())
                .map(|index| self.place(index))
                .collect(),
        }
    }

    fn place(&self, index: usize) -> (String, String) {
        let run = &self.runs[index];
        (run.stage_id.clone(), run.instance_key.clone())
    }

    fn conclude(&mut self, index: usize, outcome: Outcome, report: &Report) {
        let stale = self.moved_on(&self.runs[index]);
        let run = &mut self.runs[index];
        run.cost_usd = report.cost_usd.or(run.cost_usd);
        run.started_at = run.started_at.or(Some(self.now));
        run.verdict = Some(Verdict {
            report: json!(report),
            ..Verdict::default()
        });
        self.close(index, if stale { Outcome::Superseded } else { outcome });
    }

    fn defer(&mut self, index: usize, report: &Report) {
        let wait = Duration::seconds(report.check_after_s.unwrap_or(DEFAULT_CHECK_S).into());
        let lane = |run: &Run| matches!(&run.executor, Executor::Agent(by) if by.lane.is_some());
        let run = &mut self.runs[index];
        run.check_after = Some(self.now + wait);
        run.handle = report.handle.clone().or(run.handle.take());
        if report.started == Some(false) {
            run.resource_held = false;
            run.batch_id = None;
            if lane(run) && run.started_at.is_none() {
                self.close(index, Outcome::NotStarted);
            }
        } else {
            run.state = State::Started;
            run.started_at = run.started_at.or(Some(self.now));
        }
    }

    pub fn fail(&mut self, id: Uuid, reason: &str) -> Result<bool, Refusal> {
        let index = self.index(id)?;
        let run = &mut self.runs[index];
        if !run.open() {
            return Ok(false);
        }
        run.evidence["error"] = json!(reason);
        let skip = run.kind == Kind::Skip;
        self.close(
            index,
            if skip {
                Outcome::NotSkipped
            } else {
                Outcome::Errored
            },
        );
        Ok(true)
    }

    pub fn ask(&mut self, place: (&str, &str), digest: &str, ask: Ask) -> Uuid {
        let input = Input {
            ask: Some(ask),
            ..Input::default()
        };
        self.reserve(place, Kind::Ask, digest, input, Executor::Decision, None)
    }

    pub fn triage(&mut self, target: Uuid, executor: Option<Executor>) -> Result<Uuid, Refusal> {
        let index = self.index(target)?;
        let watched = |run: &Run| run.open() && run.target_run_id == Some(target);
        if self.runs.iter().any(watched) || self.runs[index].kind == Kind::Triage {
            return Err(Refusal::new("triage_open", target.to_string()));
        }
        let executor = executor.unwrap_or(Executor::Decision);
        let stage = self.definition.stage(&self.runs[index].stage_id);
        let decides = executor == Executor::Decision;
        let ask = stage.filter(|_| decides).map(triage_ask);
        let (place, digest) = (self.place(index), self.runs[index].input_digest.clone());
        let input = Input {
            ask,
            ..Input::default()
        };
        let place = (&*place.0, &*place.1);
        Ok(self.reserve(place, Kind::Triage, &digest, input, executor, Some(target)))
    }

    pub fn choose(&mut self, id: Uuid, choice: &str, note: Option<&str>) -> Result<bool, Refusal> {
        let index = self.index(id)?;
        let run = &self.runs[index];
        if !run.open() {
            return Ok(false);
        }
        let ask = run.input.ask.clone().unwrap_or_default();
        let named = |option: &&decision_options::AskOption| {
            option.key.as_deref() == Some(choice) || option.label == choice
        };
        let option = ask.options.iter().find(named);
        let option = option.ok_or_else(|| Refusal::new("choice_unknown", choice))?;
        let key = option.key.clone().unwrap_or_else(|| option.label.clone());
        let mut verdict = Verdict {
            choice: Some(key.clone()),
            comment: note.map(str::to_owned),
            ..Verdict::default()
        };
        let reasons: Vec<String> = [Some(&*option.label), note]
            .into_iter()
            .flatten()
            .map(str::to_owned)
            .collect();
        let kind = run.kind;
        let outcome = match kind {
            Kind::Work => {
                let stage = self.definition.stage(&run.stage_id);
                let stage = stage.ok_or_else(|| Refusal::new("unknown_stage", &run.stage_id))?;
                let fails = matches!(&stage.run, Work::Decision { decision }
                if decision.options.iter().any(|option| {
                    option.key == key && option.result == ChoiceResult::Fail
                }));
                if fails {
                    let failures = self.reader(stage, run).failures(&[], reasons)?;
                    self.runs[index].failures = Some(failures);
                    Outcome::Failed
                } else {
                    self.runs[index].picked = key.strip_prefix("pick-").map(str::to_owned);
                    Outcome::Passed
                }
            }
            _ if key == "stop" => Outcome::Stopped,
            Kind::Limit => {
                self.grant(index, &key, &ask, &reasons.join(": "), &mut verdict)?;
                Outcome::Granted
            }
            _ => {
                if run.stage_id == BUDGET_STAGE {
                    let cap = ask.caps.get(&key).copied();
                    let held = if key == "item" {
                        &mut self.cap_usd
                    } else {
                        &mut self.paid_cap_usd
                    };
                    *held = cap.or(*held);
                }
                Outcome::Granted
            }
        };
        let stale = kind == Kind::Work && self.moved_on(&self.runs[index]);
        self.runs[index].verdict = Some(verdict);
        self.runs[index].started_at = self.runs[index].started_at.or(Some(self.now));
        self.close(index, if stale { Outcome::Superseded } else { outcome });
        Ok(true)
    }

    fn grant(
        &mut self,
        index: usize,
        key: &str,
        ask: &Ask,
        reason: &str,
        verdict: &mut Verdict,
    ) -> Result<(), Refusal> {
        let (id, attempt) = (self.runs[index].id, self.runs[index].attempt);
        let (stage, instance) = self.place(index);
        let board = self.board();
        let made = board.made(&stage, &instance);
        match key {
            "retry" => {
                verdict.restarts.push((stage, instance, attempt));
                if let Some(made) = made.filter(|_| ask.targets.is_some()) {
                    self.strike(made, struck(Some(id), reason));
                }
            }
            "remake" => {
                for target in ask.targets.iter().flatten() {
                    let target = self.index(*target)?;
                    let (stage, instance) = self.place(target);
                    let attempts = self.runs.iter().filter(|run| run.at(&stage, &instance));
                    let last = attempts.map(|run| run.attempt).max().unwrap_or(0);
                    verdict.restarts.push((stage, instance, last));
                    self.runs[target].revoked_at = Some(self.now);
                    self.runs[target].outcome = Some(Outcome::Rejected);
                }
            }
            _ => {
                let (accepted, pick) = match key.strip_prefix("accept-") {
                    Some(draft) => {
                        let (attempt, name) = draft.split_once('-').unwrap_or_default();
                        let mut runs = self.runs.iter();
                        let run = runs.position(|run| {
                            run.at(&stage, &instance) && run.attempt.to_string() == attempt
                        });
                        (run, Some(name.to_owned()))
                    }
                    None => {
                        let maker = self.definition.stage(&stage);
                        (
                            made,
                            maker.and_then(|maker| self.pick(&board, maker, &instance)),
                        )
                    }
                };
                let accepted = accepted.ok_or_else(|| Refusal::new("choice_unknown", key))?;
                let run = &mut self.runs[accepted];
                run.accepted_by = Some(id);
                run.revoked_at = None;
                run.picked = pick.or(run.picked.take());
            }
        }
        Ok(())
    }

    pub fn dismiss(&mut self, id: Uuid) -> Result<bool, Refusal> {
        let index = self.index(id)?;
        let open = self.runs[index].open();
        if open {
            self.close(index, Outcome::Stopped);
        }
        Ok(open)
    }

    pub fn redo(&mut self, stage: &str, key: &str, reason: &str) -> Result<Uuid, Refusal> {
        let maker = self
            .definition
            .stage(stage)
            .filter(|stage| stage.judges.is_none());
        let made = maker.and_then(|_| self.board().made(stage, key));
        let made = made.ok_or_else(|| Refusal::new("nothing_to_redo", stage))?;
        if self.runs[made].accepted() {
            self.runs[made].revoked_at = Some(self.now);
        }
        self.strike(made, struck(None, reason));
        Ok(self.runs[made].id)
    }

    pub fn reopen(&mut self) -> Result<(), Refusal> {
        let now = self.now;
        let stopped =
            |run: &&mut Run| run.outcome == Some(Outcome::Stopped) && run.revoked_at.is_none();
        let mut reopened = 0;
        for run in self.runs.iter_mut().filter(stopped) {
            run.revoked_at = Some(now);
            reopened += 1;
        }
        if reopened == 0 {
            return Err(Refusal::new("nothing_to_reopen", ""));
        }
        Ok(())
    }

    pub fn release(&mut self, keep: impl Fn(&Run) -> bool) {
        for index in 0..self.runs.len() {
            if self.runs[index].state == State::Reserved && !keep(&self.runs[index]) {
                self.close(index, Outcome::NotStarted);
            }
        }
    }

    pub fn halt(&mut self, immediate: bool) -> Vec<Uuid> {
        let mut cancel = Vec::new();
        for index in 0..self.runs.len() {
            let run = &self.runs[index];
            let deferred = run.check_after.is_some() && !run.resource_held;
            if !run.open() {
                continue;
            } else if run.executor == Executor::Decision || (deferred && run.node_id.is_some()) {
                self.close(index, Outcome::Cancelled);
            } else if run.state == State::Reserved {
                self.close(index, Outcome::NotStarted);
            } else if immediate {
                cancel.push(run.id);
            }
        }
        cancel
    }
}

fn struck(from: Option<Uuid>, reason: &str) -> Failure {
    Failure {
        class: DEFAULT_CLASS.to_owned(),
        reasons: vec![reason.to_owned()],
        from,
        ..Failure::default()
    }
}
