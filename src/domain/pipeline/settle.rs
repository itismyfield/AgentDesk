use chrono::Duration;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::board::Case;
use super::definition::{ChoiceResult, Work, option, refused, stop};
use super::plan::Step;
use super::run::{
    Ask, Executor, Failure, Input, Kind, Outcome, Run, State, TOOL_CALLED_AT, TOOL_INTENT, Verdict,
};
use super::verdict::{Refusal, Report, Status};
use crate::domain::decision_options::AskOption;

const CHECK_S: u32 = 60;

impl Case {
    fn index(&self, id: Uuid) -> Result<usize, Refusal> {
        let found = self.runs.iter().position(|run| run.id == id);
        found.ok_or_else(|| Refusal::new("unknown_run", id.to_string()))
    }

    pub fn settle(&mut self, id: Uuid, written: &Value) -> Result<bool, Refusal> {
        let index = self.index(id)?;
        let mut run = self.runs[index].clone();
        if !run.open() {
            return Ok(false);
        }
        if run.executor == Executor::Decision {
            return Err(Refusal::new("decision_needs_choice", run.stage_id));
        }
        let report = Report::deserialize(written);
        let report = report.map_err(|error| Refusal::new("malformed", error.to_string()))?;
        run.handle = report.handle.clone().or(run.handle);
        run.cost_usd = report.cost_usd.filter(|usd| *usd >= 0.0).or(run.cost_usd);
        if report.started != Some(false) {
            run.started_at = run.started_at.or(Some(self.now));
        }
        let skip = report.measures.get("skip") == Some(&Value::Bool(true));
        let outcome = match (run.kind, report.status) {
            (_, Status::Pending) => self.defer(&mut run, &report),
            (Kind::Skip, Status::Ok) if skip => Some(Outcome::Passed),
            (Kind::Skip, _) => Some(Outcome::NotSkipped),
            (kind, Status::NeedsDecision) => {
                if let Some(code) = refused(&report.question, &report.options) {
                    return Err(Refusal::new(code, report.question));
                }
                let ask = Ask::new(report.question, report.options);
                let previous = self.runs[..index].iter().rev().filter(|by| by.beside(&run));
                if let Some(answered) = previous
                    .filter(|by| !by.voided())
                    .take_while(|by| {
                        by.input_digest == run.input_digest
                            && by.pipeline_revision_id == run.pipeline_revision_id
                            && by.revoked_at.is_none()
                            && by.evidence["manual_redo"] != true
                            && (by.kind == Kind::Ask || by.ended(Outcome::NeedsDecision))
                    })
                    .find(|by| by.answered() && by.input.ask.as_ref() == Some(&ask))
                {
                    let answer = answered.stop_reason().unwrap_or_default();
                    return Err(Refusal::new(
                        "already_answered",
                        format!("같은 질문에 이미 답했어요. 이 답으로 계속하세요. {answer}"),
                    ));
                }
                if report.owner_device == Some(true) {
                    run.evidence["owner_device"] = json!(true);
                }
                run.input.ask = Some(ask);
                if kind == Kind::Triage {
                    run.executor = Executor::Decision;
                    run.state = State::Reserved;
                    run.resource_held = false;
                    (run.node_id, run.batch_id, run.check_after) = (None, None, None);
                }
                (kind != Kind::Triage).then_some(Outcome::NeedsDecision)
            }
            (Kind::Triage, Status::Ok) => {
                self.returned(&run, &report)?;
                run.verdict.get_or_insert_default().choice = report.pick;
                Some(Outcome::Granted)
            }
            (Kind::Triage, _) => {
                let rule = "triage takes ok or needs_decision";
                return Err(Refusal::new("malformed", rule));
            }
            (_, Status::Exception) => {
                run.evidence["exception"] = json!(report.reason);
                None
            }
            _ => Some(self.read(&mut run, &report)?),
        };
        let declined = outcome.is_none() && report.started == Some(false);
        if declined && run.agent().is_none() && run.evidence[TOOL_INTENT] == true {
            run.evidence[TOOL_INTENT] = json!(false);
        }
        if let Some(fields) = run.evidence.as_object_mut() {
            fields.remove("recheck_block");
            fields.remove("cloud_lease");
            fields.remove(TOOL_CALLED_AT);
            if let Some(at) = run.check_after
                && fields.contains_key("recheck_at")
            {
                fields.insert("recheck_at".into(), json!(at));
                fields.remove("error");
                fields.remove("error_at");
            }
        }
        run.verdict.get_or_insert_default().report = written.clone();
        self.runs[index] = run;
        if let Some(outcome) = outcome {
            self.finish(index, outcome);
        }
        Ok(true)
    }

    pub(super) fn sent_back(&self) -> Vec<(usize, Failure)> {
        let granted = self.runs.iter().filter(|by| by.ended(Outcome::Granted));
        let back = granted.filter_map(|by| {
            let target = self.index(by.target_run_id?).ok()?;
            let idle = matches!(self.runs[target].state, State::Reserved | State::Settled);
            let report = Report::deserialize(&by.verdict.as_ref()?.report).ok()?;
            let made = self.returned(by, &report).ok()??;
            idle.then(|| (made, Failure::new(Some(by.id), &report.reason)))
        });
        back.collect()
    }

    fn returned(&self, run: &Run, report: &Report) -> Result<Option<usize>, Refusal> {
        match report.pick.as_deref() {
            Some("retry_stage" | "wait") => Ok(None),
            Some("return_to") if !report.reason.trim().is_empty() => {
                let mut ahead = self.ancestors(&run.input).into_iter();
                let made = ahead.find(|made| {
                    let made = &self.runs[*made];
                    let kept = made.ended(Outcome::Passed) && !made.accepted();
                    kept && made.at(&report.stage, &report.key)
                });
                let made = made.ok_or_else(|| Refusal::new("nothing_to_redo", &report.stage));
                made.map(Some)
            }
            _ => {
                let rule = "retry_stage, wait, or return_to with stage and reason";
                Err(Refusal::new("choice_unknown", rule))
            }
        }
    }

    fn defer(&self, run: &mut Run, report: &Report) -> Option<Outcome> {
        let stopping = run.evidence["cancel"] == true;
        let cloud = run.cloud().is_some();
        let wait = report.check_after_s.filter(|by| !stopping || *by < CHECK_S);
        let wait = if cloud && !stopping {
            wait.map(|by| by.max(CHECK_S))
        } else {
            wait
        };
        let wait = Duration::seconds(wait.unwrap_or(CHECK_S).into());
        let before = run.check_after.replace(self.now + wait);
        let more = wait - (before.unwrap_or(self.now) - self.now).max(Duration::zero());
        if !cloud && !stopping && (run.agent().is_some() || run.started_at.is_none()) {
            run.deadline_at = run.deadline_at.map(|at| at + more.max(Duration::zero()));
        }
        if report.started == Some(false) {
            if run.agent().is_some() && run.resource_held {
                return None;
            }
            run.resource_held = false;
            run.batch_id = None;
            let idle = run.started_at.is_none() && run.evidence["released"] == true;
            return idle.then_some(Outcome::NotStarted);
        }
        run.state = State::Started;
        None
    }

    fn finish(&mut self, index: usize, outcome: Outcome) -> bool {
        let board = self.apply();
        let stale = self.stale(&board, &self.runs[index]);
        self.close(index, if stale { Outcome::Superseded } else { outcome });
        let run = &self.runs[index];
        let watched = run.target_run_id.filter(|_| outcome == Outcome::Granted);
        let again = self.repeated(run).filter(|_| run.ended(Outcome::Passed));
        if let Some(failure) = again {
            self.strike(index, failure);
        }
        if let Some(watched) = self.runs.iter_mut().find(|run| watched == Some(run.id)) {
            watched.evidence["exception"] = Value::Null;
        }
        !stale
    }

    pub fn answer_device(
        &mut self,
        run: &Run,
        choice: Option<&str>,
        stopping: bool,
    ) -> Result<bool, Refusal> {
        let options = run.input.ask.iter().flat_map(|ask| &ask.options);
        let keys = options
            .filter(|by| by.ends_item == stopping)
            .map(|by| by.key.as_ref().unwrap_or(&by.label).as_str());
        let resume = |key: &str| {
            matches!(
                key,
                "go" | "unlock"
                    | "unlocked"
                    | "continue"
                    | "resume"
                    | "retry"
                    | "ready"
                    | "yes"
                    | "풀었어요"
                    | "계속"
            )
        };
        let answer = choice.and_then(|key| {
            keys.clone()
                .find(|k| *k == key)
                .or_else(|| keys.clone().find(|k| stopping || resume(key) && resume(k)))
        });
        match answer {
            Some(key) => self.choose(run.id, key, Some("같은 기기에 대한 답을 반영했어요.")),
            None => self.end(
                run.id,
                Outcome::Errored,
                "기기 잠금 해제를 확인하지 못했어요.",
            ),
        }
    }

    pub fn choose(&mut self, id: Uuid, choice: &str, note: Option<&str>) -> Result<bool, Refusal> {
        let index = self.index(id)?;
        let mut run = self.runs[index].clone();
        if !run.open() {
            return Ok(false);
        }
        let mut ask = run.input.ask.clone().unwrap_or_default();
        let recovering = choice == "retry" && self.tool_failure_question(&run);
        if recovering
            && !ask
                .options
                .iter()
                .any(|by| by.key.as_deref() == Some(choice))
        {
            ask.options.push(option(
                "retry",
                "다시 시도",
                "고친 도구 단계를 다시 실행해요.",
            ));
            run.input.ask = Some(ask.clone());
        }
        let opt = ask
            .options
            .iter()
            .find(|by| by.key.as_deref() == Some(choice) || !recovering && by.label == choice);
        let option = opt.ok_or_else(|| Refusal::new("choice_unknown", choice))?;
        let key = option.key.as_ref().unwrap_or(&option.label);
        let said = [Some(&*option.label), note].into_iter().flatten();
        let reason = said.collect::<Vec<_>>().join(": ");
        run.verdict = Some(Verdict {
            choice: Some(key.clone()),
            comment: note.map(str::to_owned),
            ..Verdict::default()
        });
        let stage = self.definition.stage(&run.stage_id);
        let outcome = match (run.kind, stage.map(|stage| (stage, &stage.run))) {
            _ if option.ends_item => Outcome::Stopped,
            (Kind::Work, Some((stage, Work::Decision { decision }))) => {
                let mut fails = decision.options.iter();
                if fails.any(|by| by.key == *key && by.result == ChoiceResult::Fail) {
                    run.failures =
                        Some(self.failures(stage, &run, &[], std::slice::from_ref(&reason))?);
                    Outcome::Failed
                } else {
                    run.picked = key.strip_prefix("pick-").map(str::to_owned);
                    Outcome::Passed
                }
            }
            _ => Outcome::Granted,
        };
        self.runs[index] = run;
        if self.finish(index, outcome) && outcome == Outcome::Granted {
            self.grant(index, &ask, key, &reason);
        }
        Ok(true)
    }

    fn grant(&mut self, index: usize, ask: &Ask, key: &str, reason: &str) {
        let by = self.runs[index].clone();
        match (key, ask.caps.get(key)) {
            ("item", Some(cap)) => self.cap_usd = Some(*cap),
            (_, Some(cap)) => self.paid_cap_usd = Some(*cap),
            _ => {}
        }
        let mut again = Vec::new();
        if key == "retry" && by.kind == Kind::Limit {
            if let Some(made) = self.board().made(&by.stage_id, &by.instance_key) {
                self.strike(made, Failure::new(Some(by.id), reason));
            }
            again.push(by.clone());
        }
        let accepts = ask.accepts.get(key);
        let targets = ask.targets.iter().flatten().filter(|_| key == "remake");
        for made in 0..self.runs.len() {
            let run = &mut self.runs[made];
            if let Some((_, draft)) = accepts.filter(|(id, _)| *id == run.id) {
                run.accept(by.id, draft.clone());
            }
            if targets.clone().any(|id| *id == run.id) {
                run.revoked_at = Some(self.now);
                again.push(run.clone());
                self.strike(made, Failure::new(Some(by.id), reason));
                self.reopen_merge(made, Some(by.id));
            }
        }
        let restarts = again.into_iter().map(|run| {
            let last = self.last(&run.stage_id, &run.instance_key);
            (run.stage_id, run.instance_key, last)
        });
        let restarts = restarts.collect();
        self.runs[index].verdict.get_or_insert_default().restarts = restarts;
    }

    pub fn withdraw(
        &mut self,
        run: &Run,
        until: chrono::DateTime<chrono::Utc>,
        reason: super::WaitReason,
    ) {
        if let Some(index) = self.runs.iter().position(|r| r == run && r.open()) {
            let run = &mut self.runs[index];
            run.check_after = Some(until);
            let report = if reason == super::WaitReason::ProviderLimited {
                json!({"status":"pending","started":false,"limited":true})
            } else {
                run.evidence["error"] = json!(reason.label());
                json!({"status":"pending","started":false,"provider_wait":reason})
            };
            run.verdict.get_or_insert_default().report = report;
            self.close(index, Outcome::NotStarted);
        }
    }

    pub fn end_for_review(&mut self, id: Uuid, reason: &str) -> Result<bool, Refusal> {
        self.end_run(id, Outcome::Errored, reason, true)
    }

    pub fn end(&mut self, id: Uuid, outcome: Outcome, reason: &str) -> Result<bool, Refusal> {
        self.end_run(id, outcome, reason, false)
    }

    fn end_run(
        &mut self,
        id: Uuid,
        outcome: Outcome,
        reason: &str,
        review: bool,
    ) -> Result<bool, Refusal> {
        let index = self.index(id)?;
        let run = &mut self.runs[index];
        let open = run.open() && (outcome != Outcome::NotStarted || run.state == State::Reserved);
        if open {
            run.evidence["error"] = json!(reason);
            let lane = run.kind == Kind::Work && self.spec.input.get("lane").is_some();
            if review || lane && outcome == Outcome::Errored {
                run.evidence["needs_review"] = json!(true);
            }
            let outcome = match (run.kind, outcome) {
                (Kind::Skip, Outcome::Errored) => Outcome::NotSkipped,
                _ => outcome,
            };
            self.close(index, outcome);
        }
        Ok(open)
    }

    pub fn tool_failure_question(&self, run: &Run) -> bool {
        if run.executor != Executor::Decision || run.input.ask.is_none() {
            return false;
        }
        if run.failure_limit() {
            return self
                .definition
                .stage(&run.stage_id)
                .is_some_and(|stage| stage.tool().is_some());
        }
        run.kind == Kind::Triage
            && self.runs.iter().any(|by| {
                Some(by.id) == run.target_run_id
                    && by.executor.tool().is_some()
                    && !by.open()
                    && by.ended(Outcome::Errored)
            })
    }

    pub fn redo(&mut self, stage: &str, key: &str, reason: &str) -> Result<Uuid, Refusal> {
        self.adopt_merge();
        let recovery = self
            .runs
            .iter()
            .position(|run| run.open() && run.at(stage, key) && self.tool_failure_question(run));
        if let Some(index) = recovery {
            let id = self.runs[index].id;
            self.choose(id, "retry", Some(reason))?;
            self.runs[index].evidence["manual_redo"] = json!(true);
            return Ok(id);
        }
        let maker = self.definition.stage(stage);
        let maker = maker.filter(|stage| stage.maker().is_some());
        let made = maker.and_then(|_| self.board().made(stage, key));
        let Some(made) = made else {
            return self.rerun(stage, key);
        };
        self.strike(made, Failure::new(None, reason));
        self.reopen_merge(made, None);
        let restart = (stage.to_owned(), key.to_owned(), self.last(stage, key));
        let run = &mut self.runs[made];
        run.revoked_at = run.accepted_by.map(|_| self.now);
        run.verdict.get_or_insert_default().restarts.push(restart);
        Ok(run.id)
    }

    pub fn ask(
        &mut self,
        (stage, key): (&str, &str),
        question: String,
        options: Vec<AskOption>,
    ) -> Result<Uuid, Refusal> {
        if let Some(code) = refused(&question, &options) {
            return Err(Refusal::new(code, question));
        }
        let board = self.board();
        let known = self.definition.stage(stage);
        let known = known.is_some_and(|stage| !self.skipped(stage));
        let listed = board.slots(stage);
        let listed = listed.is_none_or(|slots| slots.contains_key(key));
        let begun = |run: &Run| run.at(stage, key) && (run.open() || run.worked());
        if !known || !listed || self.runs.iter().any(begun) {
            return Err(Refusal::new("stage_not_waiting", stage));
        }
        Ok(self.question((stage, key), Ask::new(question, options)))
    }

    pub fn ask_next(&mut self, question: String) -> Result<Uuid, Refusal> {
        let board = self.apply();
        let waiting = self.definition.stages.iter().find_map(|stage| {
            let mut slots = board.slots(&stage.id)?.iter();
            let (key, _) = slots.find(|(key, slot)| {
                let open = |run: &Run| run.at(&stage.id, key) && run.open();
                slot.input.is_some() && slot.made.is_none() && !self.runs.iter().any(open)
            })?;
            Some((stage.id.clone(), key.clone()))
        });
        let (stage, key) = waiting.ok_or_else(|| Refusal::new("stage_not_waiting", &*question))?;
        let go = option("go", "계속 진행", "이 기다림만 풀고 차례가 되면 시작해요.");
        let ask = Ask::new(question, vec![go, stop()]);
        Ok(self.question((&stage, &key), ask))
    }

    pub fn review_wait(&mut self, question: String, review: Value) -> Result<(), Refusal> {
        let id = self.ask_next(question)?;
        let i = self.index(id)?;
        let run = &mut self.runs[i];
        if review.is_object()
            && review["needs"].is_null()
            && let Some(ask) = &mut run.input.ask
        {
            ask.options
                .push(option("wait", "기다리기", "정한 시각을 기다려요."));
        }
        if review["split"].is_string()
            && let Some(ask) = &mut run.input.ask
        {
            let detail = "실패한 일감은 취소하고 남은 완료 기준을 새 일감으로 나눠요.";
            ask.options = vec![option("go", "다시 나누기", detail), stop()];
        }
        run.evidence = json!({"waiting_condition":true,"hold_review":review});
        Ok(())
    }

    fn question(&mut self, place: (&str, &str), ask: Ask) -> Uuid {
        let step = Step {
            kind: Kind::Ask,
            ask: Some(ask),
            ..Step::default()
        };
        let run = self.reserve(place, step, "", Input::default(), Executor::Decision);
        let id = run.id;
        self.runs.push(run);
        id
    }

    pub fn reopen(&mut self) -> Result<(), Refusal> {
        let mut reopened = Err(Refusal::new("nothing_to_reopen", ""));
        for run in &mut self.runs {
            if run.ended(Outcome::Stopped) && run.revoked_at.is_none() {
                run.revoked_at = Some(self.now);
                reopened = Ok(());
            }
        }
        reopened
    }

    pub fn release(&mut self, keep: impl Fn(&Run) -> bool) {
        for index in 0..self.runs.len() {
            let run = &mut self.runs[index];
            let waits = run.state == State::Consumed && run.check_after.is_some();
            if !run.open()
                || run.executor == Executor::Decision
                || run.cloud().is_some() && run.external_action()
                || keep(run)
            {
                continue;
            } else if run.state == State::Reserved || waits && run.started_at.is_none() {
                self.close(index, Outcome::NotStarted);
            } else if run.started_at.is_none() {
                run.evidence["released"] = json!(true);
            }
        }
    }

    pub fn halt(&mut self, immediate: bool) -> Vec<Uuid> {
        let mut cancel = Vec::new();
        for index in 0..self.runs.len() {
            let run = &mut self.runs[index];
            let deferred =
                run.check_after.is_some() && !run.resource_held && !run.external_action();
            if !run.open() {
                continue;
            } else if run.executor == Executor::Decision || deferred {
                self.close(index, Outcome::Cancelled);
            } else if run.state == State::Reserved {
                self.close(index, Outcome::NotStarted);
            } else if immediate {
                if run.cloud().is_some() {
                    run.evidence["cancel"] = json!(true);
                }
                cancel.push(run.id);
            } else if run.cloud().is_none()
                && run.agent().is_some()
                && run.check_after.take().is_some()
            {
                run.evidence["cancel"] = json!(true);
                cancel.push(run.id);
            }
        }
        cancel
    }
}
