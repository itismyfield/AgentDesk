use std::collections::{BTreeMap, BTreeSet};
use std::iter::Peekable;

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::definition::{
    BUDGET_STAGE, Candidate, Definition, LimitChoice, Stage, Tool, Work, elements, pick_option,
    plain_option,
};
use super::{
    Ask, Draft, Executor, Failure, Input, ItemStatus, Kind, Outcome, Owner, Ref, Run, Spec, State,
    digest,
};
use crate::domain::decision_options::AskOption;

const RETRY_MINUTES: [i64; 3] = [1, 5, 15];
const REPOST_MINUTES: i64 = 60;
const RECENT_ROUNDS: usize = 3;
const BUDGET_MARGIN: f64 = 1.25;

#[derive(Clone, Debug)]
pub struct Case {
    pub definition: Definition,
    pub tools: BTreeMap<String, Tool>,
    pub item_uid: Uuid,
    pub revision_id: Uuid,
    pub control_epoch: i64,
    pub level: Option<String>,
    pub spec: Spec,
    pub cap_usd: Option<f64>,
    pub paid_cap_usd: Option<f64>,
    pub runs: Vec<Run>,
    pub now: DateTime<Utc>,
}

pub struct Desk<'a> {
    pub owner: Owner,
    pub owners: &'a BTreeMap<String, Owner>,
    pub only: Option<(&'a str, &'a str)>,
    pub seat: bool,
    pub load: &'a dyn Fn(&Stage, &Candidate) -> Result<usize, &'static str>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Plan {
    pub reserved: Vec<Uuid>,
    pub cancel: Vec<Uuid>,
    pub waiting: Vec<Waiting>,
    pub shadow: Vec<(String, String)>,
    pub status: ItemStatus,
    pub released: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Waiting {
    pub stage: String,
    pub key: String,
    pub reason: &'static str,
    pub until: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StageView {
    pub id: String,
    pub key: String,
    pub state: Value,
    pub attempt: usize,
    pub run_id: Option<Uuid>,
    pub thread: Option<Value>,
}

#[derive(Debug, Default)]
pub(super) struct Slot {
    pub input: Option<Input>,
    pub digest: String,
    pub made: Option<usize>,
    pub passed: bool,
    failing: Option<usize>,
}

type Place = (String, String);
type Escalations = BTreeMap<Place, BTreeSet<Uuid>>;

#[derive(Debug, Default)]
pub struct Board {
    keys: BTreeMap<String, Option<Vec<String>>>,
    slots: BTreeMap<Place, Slot>,
}

impl Board {
    pub(super) fn slot(&self, stage: &str, key: &str) -> Option<&Slot> {
        self.slots.get(&(stage.to_owned(), key.to_owned()))
    }

    pub(super) fn made(&self, stage: &str, key: &str) -> Option<usize> {
        self.slot(stage, key)?.made
    }

    fn passed(&self, stage: &str, key: &str) -> bool {
        self.slot(stage, key).is_some_and(|slot| slot.passed)
    }

    fn complete(&self, stage: &str) -> bool {
        match self.keys.get(stage) {
            Some(Some(keys)) => keys.iter().all(|key| self.passed(stage, key)),
            Some(None) => false,
            None => true,
        }
    }
}

#[derive(Default)]
struct Aim {
    own: bool,
    moved: bool,
    live: Vec<(usize, Failure)>,
    accepted: BTreeSet<Uuid>,
}

struct Step {
    kind: Kind,
    ask: Option<Ask>,
    target: Option<Uuid>,
    errors: usize,
}

enum Next {
    Idle,
    Wait(&'static str, Option<DateTime<Utc>>),
    Start(Step),
}

fn idle(run: &Run) -> bool {
    use Outcome::{Cancelled, NotStarted, Superseded};
    matches!(run.outcome, Some(Cancelled | NotStarted | Superseded))
}

fn trail<'r>(
    past: &mut Peekable<impl Iterator<Item = &'r Run>>,
    kind: Kind,
) -> (usize, Option<DateTime<Utc>>) {
    let errored = |run: &Run| run.kind == kind && run.outcome == Some(Outcome::Errored);
    let mut errors = 0;
    let mut last = None;
    while let Some(run) = past.next_if(|run| idle(run) || errored(run)) {
        if errored(run) {
            errors += 1;
            last = last.or(run.settled_at);
        }
    }
    (errors, last)
}

impl Case {
    pub(super) fn skipped(&self, stage: &Stage) -> bool {
        let maker = stage.judges.as_deref().unwrap_or(&stage.id);
        let maker = self.definition.stage(maker);
        maker.is_some_and(|maker| maker.optional && self.spec.skip.contains(&maker.id))
    }

    pub fn board(&self) -> Board {
        let mut board = Board::default();
        for node in self.definition.order() {
            let id = node.trim_end_matches('!');
            let stage = self.definition.stage(id);
            let Some(stage) = stage.filter(|stage| !self.skipped(stage)) else {
                continue;
            };
            if stage.judges.is_none() && node == id {
                for key in board.keys[id].clone().into_iter().flatten() {
                    let passed = self.cleared(&board, stage, &key);
                    let slot = board.slots.get_mut(&(id.to_owned(), key));
                    slot.into_iter().for_each(|slot| slot.passed = passed);
                }
                continue;
            }
            let keys = self.keys(&board, stage);
            for key in keys.iter().flatten() {
                let slot = self.examine(&board, stage, key);
                board.slots.insert((id.to_owned(), key.clone()), slot);
            }
            board.keys.insert(id.to_owned(), keys);
        }
        board
    }

    fn listed<'a>(&'a self, board: &Board, stage: &Stage) -> Option<Vec<(String, &'a Value)>> {
        let (source, output) = self.definition.each(stage)?;
        let made = board
            .made(source, "")
            .filter(|_| board.passed(source, ""))?;
        elements(self.runs[made].artifact(output)?.value.as_ref()?)
    }

    fn keys(&self, board: &Board, stage: &Stage) -> Option<Vec<String>> {
        if self.definition.each(stage).is_none() {
            return Some(vec![String::new()]);
        }
        let listed = self.listed(board, stage)?;
        Some(listed.into_iter().map(|(key, _)| key).collect())
    }

    fn matching(&self, board: &Board, other: &Stage, stage: &Stage, key: &str) -> Vec<String> {
        match (self.definition.each(other), self.definition.each(stage)) {
            (None, _) => vec![String::new()],
            (Some(_), Some(_)) => vec![key.to_owned()],
            (Some(_), None) => board
                .keys
                .get(&other.id)
                .cloned()
                .flatten()
                .unwrap_or_default(),
        }
    }

    fn examine(&self, board: &Board, stage: &Stage, key: &str) -> Slot {
        let judged = stage
            .judges
            .as_deref()
            .and_then(|target| board.made(target, key));
        if judged.is_some_and(|run| self.runs[run].accepted()) {
            return Slot {
                passed: true,
                ..Slot::default()
            };
        }
        let Some(input) = self.input(board, stage, key) else {
            return Slot::default();
        };
        let refs: Vec<_> = (input.refs.iter())
            .map(|r| (&r.stage, &r.key, &r.output, &r.hash))
            .collect();
        let content = (&self.spec.body, &self.spec.acceptance, &self.spec.input);
        let content = stage.role().map(|_| digest(&content));
        let digest = digest(&(digest(stage), refs, content));
        let reset = self.reset(&stage.id, key);
        let mut accepted = None;
        let mut last = None;
        for (index, run) in self.runs.iter().enumerate() {
            let judged = matches!(
                run.outcome,
                Some(Outcome::Passed | Outcome::Rejected | Outcome::Failed)
            );
            let mine = run.at(&stage.id, key) && run.input_digest == digest;
            if mine && judged && run.revoked_at.is_none() {
                last = Some(index);
                accepted = accepted.or(run.accepted().then_some(index));
            }
        }
        let with = |outcome| last.filter(|run: &usize| self.runs[*run].outcome == Some(outcome));
        let made = accepted.or(with(Outcome::Passed));
        let failing = with(Outcome::Failed).filter(|run| self.runs[*run].attempt > reset);
        Slot {
            input: Some(input),
            digest,
            made,
            passed: stage.judges.is_some() && made.is_some(),
            failing: failing.filter(|_| made.is_none()),
        }
    }

    fn input(&self, board: &Board, stage: &Stage, key: &str) -> Option<Input> {
        let mut input = Input::default();
        if let Some((source, output)) = self.definition.each(stage) {
            let listed = self.listed(board, stage)?;
            let (_, element) = listed.into_iter().find(|(listed, _)| listed == key)?;
            input.refs.push(Ref {
                stage: source.to_owned(),
                key: key.to_owned(),
                output: output.to_owned(),
                hash: digest(element),
                run_id: self.runs[board.made(source, "")?].id,
            });
            input.element = Some(element.clone());
        }
        let judged = stage
            .judges
            .as_deref()
            .and_then(|target| self.definition.stage(target));
        if let Some(judged) = judged {
            let made = &self.runs[board.made(&judged.id, key)?];
            input.refs.extend(refs(made, None));
            input.candidates = self.surviving(board, stage, judged, key, made);
        }
        for need in self.definition.needs(stage) {
            let needed = self.definition.stage(need)?;
            let maker = needed.judges.as_deref().unwrap_or(need);
            if self.skipped(needed) {
                continue;
            }
            if self.definition.each(needed).is_some() && board.keys.get(need)?.is_none() {
                return None;
            }
            for key in self.matching(board, needed, stage, key) {
                if !board.passed(need, &key) {
                    return None;
                }
                if stage.judges.as_deref() != Some(maker) {
                    let maker = self.definition.stage(maker)?;
                    let made = &self.runs[board.made(&maker.id, &key)?];
                    let several = maker.candidates > 1;
                    let pick = if several {
                        Some(self.pick(board, maker, &key)?)
                    } else {
                        None
                    };
                    input.refs.extend(refs(made, pick.as_deref()));
                }
            }
        }
        input.refs.sort();
        input.refs.dedup();
        Some(input)
    }

    fn surviving(
        &self,
        board: &Board,
        stage: &Stage,
        judged: &Stage,
        key: &str,
        made: &Run,
    ) -> Vec<String> {
        let needs = self.definition.needs(stage);
        let passing = |name: &String| {
            (self.definition.judges_of(&judged.id))
                .filter(|judge| needs.contains(&*judge.id))
                .filter_map(|judge| self.runs[board.made(&judge.id, key)?].verdict.as_ref())
                .all(|verdict| verdict.passing.is_empty() || verdict.passing.contains(name))
        };
        let names = made
            .outputs
            .iter()
            .flatten()
            .map(|draft| draft.name.clone());
        names.filter(passing).collect()
    }

    pub(super) fn pick(&self, board: &Board, maker: &Stage, key: &str) -> Option<String> {
        let made = &self.runs[board.made(&maker.id, key)?];
        if made.accepted() {
            return made.picked.clone();
        }
        let picker = self.definition.picker(maker)?;
        self.runs[board.made(&picker.id, key)?].picked.clone()
    }

    fn cleared(&self, board: &Board, stage: &Stage, key: &str) -> bool {
        let Some(made) = board.made(&stage.id, key) else {
            return false;
        };
        let mut judges = self.definition.judges_of(&stage.id);
        let mut early = self
            .definition
            .early(stage)
            .filter_map(|id| self.definition.stage(id));
        (self.runs[made].accepted() || judges.all(|judge| board.passed(&judge.id, key)))
            && early.all(|maker| {
                self.skipped(maker)
                    || (self.matching(board, maker, stage, key).iter())
                        .all(|key| board.passed(&maker.id, key))
            })
    }

    fn reset(&self, stage: &str, key: &str) -> i32 {
        let restarts = self.runs.iter().filter_map(|run| run.verdict.as_ref());
        (restarts.flat_map(|verdict| &verdict.restarts))
            .filter(|(at, instance, _)| at == stage && instance == key)
            .map(|(_, _, attempt)| *attempt)
            .max()
            .unwrap_or(0)
    }

    pub(super) fn ancestors(&self, input: &Input) -> BTreeSet<usize> {
        let mut found = BTreeSet::new();
        let mut open: Vec<Uuid> = input.refs.iter().map(|r| r.run_id).collect();
        while let Some(id) = open.pop() {
            let Some(index) = self.runs.iter().position(|run| run.id == id) else {
                continue;
            };
            if found.insert(index) {
                open.extend(self.runs[index].input.refs.iter().map(|r| r.run_id));
            }
        }
        found
    }

    fn blamed<'a>(&'a self, run: &'a Run) -> Vec<(&'a Failure, &'a str, Option<usize>)> {
        let Some(stage) = self.definition.stage(&run.stage_id) else {
            return Vec::new();
        };
        let ancestors = self.ancestors(&run.input);
        let mut blamed = Vec::new();
        for failure in run.reasons().filter(|failure| failure.from == Some(run.id)) {
            let Some(target) = self.definition.target(stage, &failure.class) else {
                continue;
            };
            let single = self
                .definition
                .stage(target)
                .and_then(|made| self.definition.each(made));
            let keys = if self.definition.listed(stage, target) {
                failure.keys.clone()
            } else {
                vec![single.map_or(String::new(), |_| run.instance_key.clone())]
            };
            blamed.extend(keys.into_iter().map(|key| {
                let mut seen = ancestors.iter().rev().copied();
                (
                    failure,
                    target,
                    seen.find(|seen| self.runs[*seen].at(target, &key)),
                )
            }));
        }
        blamed
    }

    fn aim(&self, board: &Board, index: usize) -> Aim {
        let mut aim = Aim::default();
        for (failure, target, seen) in self.blamed(&self.runs[index]) {
            if target == self.runs[index].stage_id {
                aim.own = true;
                continue;
            }
            let Some(seen) = seen.map(|seen| &self.runs[seen]) else {
                continue;
            };
            match board.made(target, &seen.instance_key) {
                Some(made) if self.runs[made].outputs == seen.outputs => {
                    if self.runs[made].accepted() {
                        aim.accepted.insert(self.runs[made].id);
                    } else {
                        aim.live.push((made, failure.clone()));
                    }
                }
                _ => aim.moved = true,
            }
        }
        aim
    }

    fn repeated(&self, made: usize) -> Option<(usize, Failure)> {
        let run = &self.runs[made];
        let twin = self.runs.iter().find(|old| {
            old.at(&run.stage_id, &run.instance_key)
                && old.input_digest == run.input_digest
                && old.outcome == Some(Outcome::Rejected)
                && old.outputs == run.outputs
                && old.reasons().any(|failure| failure.from.is_none())
        })?;
        let failure = twin.reasons().find(|failure| failure.from.is_none())?;
        let mut failure = failure.clone();
        failure.from = Some(twin.id);
        (!run.accepted() && twin.id != run.id).then_some((made, failure))
    }

    pub(super) fn strike(&mut self, index: usize, failure: Failure) {
        let run = &mut self.runs[index];
        let failures = run.failures.get_or_insert_default();
        if !(failures.iter()).any(|old| old.from == failure.from && old.class == failure.class) {
            failures.push(failure);
        }
        run.outcome = Some(Outcome::Rejected);
    }

    fn apply(&mut self) -> Board {
        let board = loop {
            let board = self.board();
            let makers = |place: &Place| {
                let stage = self.definition.stage(&place.0);
                stage.is_some_and(|stage| stage.judges.is_none())
            };
            let made = (board.slots.iter())
                .filter(|(place, _)| makers(place))
                .filter_map(|(_, slot)| self.repeated(slot.made?));
            let failing = board.slots.values().filter_map(|slot| slot.failing);
            let strikes: Vec<_> = (failing.flat_map(|index| self.aim(&board, index).live))
                .chain(made)
                .collect();
            if strikes.is_empty() {
                break board;
            }
            for (index, failure) in strikes {
                self.strike(index, failure);
            }
        };
        let failed = self
            .runs
            .iter()
            .filter(|run| run.outcome == Some(Outcome::Failed));
        let late: Vec<(usize, Failure)> = failed
            .flat_map(|run| self.blamed(run))
            .filter_map(|(failure, _, seen)| Some((seen?, failure.clone())))
            .filter(|(seen, _)| self.runs[*seen].outcome == Some(Outcome::Rejected))
            .collect();
        for (index, failure) in late {
            self.strike(index, failure);
        }
        board
    }

    fn escalations(&self, board: &Board) -> Escalations {
        let mut escalations = Escalations::new();
        for ((id, key), slot) in &board.slots {
            let Some(failing) = slot.failing else {
                continue;
            };
            let aim = self.aim(board, failing);
            let stage = self
                .definition
                .stage(id)
                .and_then(|stage| stage.judges.clone());
            if !aim.own && !aim.moved {
                let place = (stage.unwrap_or_else(|| id.clone()), key.clone());
                escalations.entry(place).or_default().extend(aim.accepted);
            }
        }
        escalations
    }

    fn stale(&self, board: &Board, escalations: &Escalations, run: &Run) -> bool {
        let watched = run
            .target_run_id
            .and_then(|id| self.runs.iter().find(|run| run.id == id));
        if run.stage_id == BUDGET_STAGE || watched.is_some_and(Run::open) {
            return false;
        }
        let targets = run.input.ask.as_ref().and_then(|ask| ask.targets.as_ref());
        let place = (run.stage_id.clone(), run.instance_key.clone());
        let asked = escalations
            .get(&place)
            .map(|targets| targets.iter().copied().collect());
        if targets.is_some() && asked.as_ref() != targets {
            return true;
        }
        match board.slots.get(&place) {
            Some(slot) if slot.input.is_none() => slot.passed,
            Some(slot) => !run.input_digest.is_empty() && slot.digest != run.input_digest,
            None => !matches!(board.keys.get(&run.stage_id), Some(None)),
        }
    }

    fn next(&self, board: &Board, escalations: &Escalations, stage: &Stage, key: &str) -> Next {
        let open = |id: &str| self.runs.iter().any(|run| run.at(id, key) && run.open());
        let Some(slot) = board.slot(&stage.id, key).filter(|_| !open(&stage.id)) else {
            return Next::Idle;
        };
        let history: Vec<&Run> = (self.runs.iter())
            .filter(|run| run.at(&stage.id, key))
            .filter(|run| run.input_digest == slot.digest || run.input_digest.is_empty())
            .collect();
        if let Some(targets) = escalations.get(&(stage.id.clone(), key.to_owned())) {
            let appeal = self.appeal(stage, targets, slot.made.is_some());
            return self.pace(&history, Kind::Limit, Some(appeal));
        }
        let mut asks = history.iter().rev().filter(|run| run.kind == Kind::Ask);
        let asked = asks
            .next()
            .filter(|run| run.outcome != Some(Outcome::Granted));
        if let Some(asked) = asked.filter(|_| !slot.passed && slot.made.is_none()) {
            return self.pace(&history, Kind::Ask, asked.input.ask.clone());
        }
        let escalated = slot.failing.map(|failing| self.aim(board, failing));
        let escalated = escalated.is_some_and(|aim| !aim.own && !aim.moved);
        if slot.passed || slot.made.is_some() || slot.input.is_none() || escalated {
            return Next::Idle;
        }
        let mut works = history
            .iter()
            .rev()
            .filter(|run| run.kind == Kind::Work && !idle(run));
        let rejected = works
            .next()
            .is_some_and(|run| run.outcome == Some(Outcome::Rejected));
        if rejected
            && self
                .definition
                .judges_of(&stage.id)
                .any(|judge| open(&judge.id))
        {
            return Next::Wait("judging", None);
        }
        if let Some((class, count)) = self.over_limit(stage, key, &history) {
            let ask = self.limit_ask(stage, class, count, &history);
            return self.pace(&history, Kind::Limit, Some(ask));
        }
        let ask = match &stage.run {
            Work::Decision { decision } => {
                let candidates = &slot
                    .input
                    .as_ref()
                    .map_or(&[][..], |input| &input.candidates);
                let several = stage
                    .judges
                    .as_deref()
                    .and_then(|id| self.definition.stage(id));
                let several = several.is_some_and(|judged| judged.candidates > 1);
                let picks = candidates
                    .iter()
                    .filter(|_| several)
                    .map(|name| pick_option(name));
                Some(Ask {
                    question: decision.ask.clone(),
                    options: decision.options(picks.collect()),
                    ..Ask::default()
                })
            }
            _ => None,
        };
        let asked = history
            .iter()
            .any(|run| run.outcome == Some(Outcome::NotSkipped));
        let skips = stage.skip_if.is_some() && !asked;
        self.pace(&history, if skips { Kind::Skip } else { Kind::Work }, ask)
    }

    fn pace(&self, history: &[&Run], kind: Kind, ask: Option<Ask>) -> Next {
        let mut past = history.iter().rev().copied().peekable();
        let (triages, triaged_at) = trail(&mut past, Kind::Triage);
        let (errors, errored_at) = trail(&mut past, kind);
        let exhausted = triages > 0 || errors > RETRY_MINUTES.len();
        let (kind, errors, at) = if ask.is_none() && exhausted {
            (Kind::Triage, triages, triaged_at)
        } else {
            (kind, errors, errored_at)
        };
        if let Some(at) = at {
            let minutes = RETRY_MINUTES
                .get(errors - 1)
                .copied()
                .unwrap_or(REPOST_MINUTES);
            let until = at + Duration::minutes(minutes);
            if self.now < until {
                return Next::Wait("retry_after", Some(until));
            }
        }
        let mut errored = (history.iter().rev()).filter(|run| run.kind != Kind::Triage);
        let target = errored.find(|run| run.outcome == Some(Outcome::Errored));
        Next::Start(Step {
            kind,
            ask,
            target: target.filter(|_| kind == Kind::Triage).map(|run| run.id),
            errors,
        })
    }

    fn over_limit<'a>(
        &self,
        stage: &Stage,
        key: &str,
        history: &[&'a Run],
    ) -> Option<(&'a str, usize)> {
        let reset = self.reset(&stage.id, key);
        let mut counts: BTreeMap<&str, BTreeSet<i32>> = BTreeMap::new();
        for run in history.iter().filter(|run| run.attempt > reset) {
            if !matches!(run.outcome, Some(Outcome::Rejected | Outcome::Failed)) {
                continue;
            }
            for failure in run.reasons().filter(|failure| failure.from.is_some()) {
                let own = failure.from == Some(run.id);
                let target = self.definition.target(stage, &failure.class);
                if !own || target == Some(&*stage.id) {
                    counts
                        .entry(&failure.class)
                        .or_default()
                        .insert(run.attempt);
                }
            }
        }
        let mut counts = counts.into_iter().map(|(class, runs)| (class, runs.len()));
        counts.find(|(class, count)| *count >= stage.limit(class))
    }

    pub fn round(&self, run: &Run) -> usize {
        let earlier = self
            .runs
            .iter()
            .filter(|old| old.at(&run.stage_id, &run.instance_key));
        (earlier.filter(|old| old.kind == Kind::Work && !idle(old)))
            .filter(|old| old.attempt <= run.attempt)
            .count()
    }

    fn limit_ask(&self, stage: &Stage, class: &str, count: usize, history: &[&Run]) -> Ask {
        let retry = plain_option("retry", "다시 시도");
        let stop = plain_option("stop", "중단");
        let mut options = Vec::new();
        for choice in &stage.on_limit {
            match choice {
                LimitChoice::Retry => options.push(retry.clone()),
                LimitChoice::Stop => options.push(stop.clone()),
                LimitChoice::Accept => options.extend(self.best_drafts(history)),
            }
        }
        for option in [stop, retry] {
            if options.len() < 2 && !options.contains(&option) {
                options.push(option);
            }
        }
        Ask {
            question: format!(
                "{} 단계가 {class} 이유로 {count}회 떨어졌습니다.",
                stage.name
            ),
            options,
            ..Ask::default()
        }
    }

    fn best_drafts(&self, history: &[&Run]) -> Vec<AskOption> {
        let rejected = |run: &&&Run| run.outcome == Some(Outcome::Rejected);
        (history.iter().rev().filter(rejected).take(RECENT_ROUNDS))
            .filter_map(|run| {
                let judges = (self.runs.iter())
                    .filter(|judge| judge.input.refs.iter().any(|r| r.run_id == run.id))
                    .filter_map(|judge| judge.verdict.as_ref());
                let mut scores: BTreeMap<&str, usize> = BTreeMap::new();
                for (name, score) in judges.flat_map(|verdict| &verdict.scores) {
                    *scores.entry(name).or_default() += score;
                }
                let score = |draft: &&Draft| scores.get(&*draft.name).copied().unwrap_or(0);
                let name = &run.outputs.as_ref()?.iter().rev().max_by_key(score)?.name;
                let round = self.round(run);
                let key = format!("accept-{}-{name}", run.attempt);
                Some(plain_option(&key, &format!("{round}회차 {name}")))
            })
            .collect()
    }

    fn appeal(&self, stage: &Stage, targets: &BTreeSet<Uuid>, made: bool) -> Ask {
        let mut options = vec![plain_option("retry", "이 단계만 다시")];
        if !targets.is_empty() {
            options.push(plain_option("remake", "받아들인 것을 거두고 다시"));
        }
        if made && stage.on_limit.contains(&LimitChoice::Accept) {
            options.push(plain_option("accept", "그대로 쓰기"));
        }
        options.push(plain_option("stop", "중단"));
        Ask {
            question: format!(
                "{} 단계의 판정이 다시 만들 수 없는 결과를 지목했습니다.",
                stage.name
            ),
            options,
            targets: Some(targets.iter().copied().collect()),
            ..Ask::default()
        }
    }

    fn price(&self, stage: &Stage, element: Option<&Value>) -> Option<f64> {
        let price = self.tools.get(&stage.tool()?.tool)?.paid.as_ref()?;
        let amount = match &price.per {
            Some(field) => element.and_then(|element| element[field].as_f64()),
            None => Some(1.0),
        };
        let whole = self.definition.budget_usd.unwrap_or_default();
        Some(amount.map_or(whole, |amount| {
            price.usd * f64::from(stage.candidates) * amount
        }))
    }

    fn needed_usd(&self, board: &Board) -> BTreeMap<String, f64> {
        let mut needed: BTreeMap<String, f64> = BTreeMap::new();
        for run in &self.runs {
            let unstarted = !run.open() && run.started_at.is_none();
            let usd = run.cost_usd.or(run.estimate_usd).filter(|_| !unstarted);
            if let Some(usd) = usd {
                *needed.entry(run.stage_id.clone()).or_default() += usd;
            }
        }
        for stage in self
            .definition
            .stages
            .iter()
            .filter(|stage| !self.skipped(stage))
        {
            let listed = self.listed(board, stage).unwrap_or_default();
            for key in board.keys.get(&stage.id).into_iter().flatten().flatten() {
                let made = board.passed(&stage.id, key) || board.made(&stage.id, key).is_some();
                let open = self
                    .runs
                    .iter()
                    .any(|run| run.at(&stage.id, key) && run.open());
                let element = listed.iter().find(|(listed, _)| listed == key);
                let price = self.price(stage, element.map(|(_, element)| *element));
                if let Some(usd) = price.filter(|_| !made && !open) {
                    *needed.entry(stage.id.clone()).or_default() += usd;
                }
            }
        }
        needed
    }

    pub fn spent_usd(&self) -> f64 {
        (self.runs.iter().filter(|run| run.started_at.is_some()))
            .filter_map(|run| run.cost_usd.or(run.estimate_usd))
            .sum()
    }

    fn fund(&mut self, board: &Board, wanted: bool, plan: &mut Plan) -> bool {
        let needed = self.needed_usd(board);
        let need: f64 = needed.values().sum();
        let cap = self
            .cap_usd
            .into_iter()
            .chain(self.paid_cap_usd)
            .reduce(f64::max);
        let funded = cap.is_some_and(|cap| need <= cap + 1e-6);
        let budget = |run: &Run| run.stage_id == BUDGET_STAGE;
        let open = self.runs.iter().position(|run| budget(run) && run.open());
        if let Some(open) = open.filter(|_| funded) {
            self.close(open, Outcome::Superseded);
        }
        if funded || open.is_some() || !wanted {
            return funded;
        }
        let item = (need * BUDGET_MARGIN).ceil().max(1.0);
        let mut caps = BTreeMap::from([("item".to_owned(), item)]);
        let mut options = vec![plain_option("item", &format!("이번 일감만 {item}달러까지"))];
        if let Some(usd) = self.definition.budget_usd.filter(|usd| *usd >= need) {
            caps.insert("project".to_owned(), usd);
            options.push(plain_option(
                "project",
                &format!("앞으로 일감마다 {usd}달러까지"),
            ));
        }
        options.push(plain_option("stop", "중단"));
        let listed: Vec<_> = (needed.iter())
            .map(|(stage, usd)| format!("{stage} {usd:.2}"))
            .collect();
        let ask = Ask {
            question: format!("예상 금액은 {need:.2}달러입니다: {}", listed.join(", ")),
            options,
            targets: None,
            caps,
        };
        let history: Vec<&Run> = self.runs.iter().filter(|run| budget(run)).collect();
        match self.pace(&history, Kind::Ask, Some(ask)) {
            Next::Start(step) => {
                let input = Input {
                    ask: step.ask,
                    ..Input::default()
                };
                let place = (BUDGET_STAGE, "");
                let run = self.reserve(place, Kind::Ask, "", input, Executor::Decision, None);
                plan.reserved.push(run);
            }
            Next::Wait(reason, until) => plan.waiting.push(Waiting {
                stage: BUDGET_STAGE.to_owned(),
                key: String::new(),
                reason,
                until,
            }),
            Next::Idle => {}
        }
        false
    }

    fn candidate(
        &self,
        stage: &Stage,
        key: &str,
        input: &Input,
        role: &str,
        desk: &Desk,
    ) -> Result<Candidate, &'static str> {
        let of = |run: &Run| match &run.executor {
            Executor::Agent(candidate) => Some(candidate.clone()),
            _ => None,
        };
        let past = || self.runs.iter().rev().filter(|run| run.at(&stage.id, key));
        let judged = stage.judges.is_some() && stage.role() == Some(role);
        let mut blamed: BTreeSet<&str> = self.definition.targets(stage).into_values().collect();
        blamed.extend(stage.judges.as_deref());
        let makers: Vec<Candidate> = (self.ancestors(input).into_iter())
            .map(|index| &self.runs[index])
            .filter(|run| judged && blamed.contains(&*run.stage_id))
            .filter_map(of)
            .collect();
        let works = past().filter(|run| run.kind == Kind::Work && !idle(run));
        let previous = (works
            .filter(|run| run.outcome != Some(Outcome::Errored))
            .find_map(of))
        .filter(|_| stage.role() == Some(role));
        let refused = |candidate: &Candidate| {
            past().any(|run| {
                run.outcome == Some(Outcome::NotStarted)
                    && run.check_after.is_some_and(|until| until > self.now)
                    && of(run).as_ref() == Some(candidate)
            })
        };
        let mut reason = "no_candidate";
        let mut ranked = Vec::new();
        for candidate in self.definition.pool(role, self.level.as_deref()) {
            let own = makers
                .iter()
                .any(|maker| maker.subject() == candidate.subject());
            if own || refused(candidate) || (previous.is_some() && !candidate.rework) {
                continue;
            }
            match (desk.load)(stage, candidate) {
                Ok(load) => {
                    let errored = past().any(|run| {
                        run.outcome == Some(Outcome::Errored) && of(run).as_ref() == Some(candidate)
                    });
                    let other = previous
                        .as_ref()
                        .is_some_and(|previous| previous != candidate);
                    let near = makers
                        .iter()
                        .any(|maker| maker.provider == candidate.provider);
                    ranked.push(((errored, other, near, load), candidate));
                }
                Err(blocked) => reason = blocked,
            }
        }
        ranked.sort_by_key(|(rank, _)| *rank);
        ranked
            .first()
            .map(|(_, candidate)| (*candidate).clone())
            .ok_or(reason)
    }

    fn begin(
        &mut self,
        (stage, key): (&Stage, &str),
        step: Step,
        input: Input,
        digest: &str,
        funded: bool,
        desk: &Desk,
    ) -> Result<Uuid, &'static str> {
        let mut input = input;
        let human = step.ask.is_some();
        input.ask = step.ask;
        if !human && !desk.seat {
            return Err("seat");
        }
        if step.kind == Kind::Work && !funded && self.price(stage, None).is_some() {
            return Err("budget");
        }
        let triage = step.kind == Kind::Triage;
        let executor = match (&stage.run, &stage.skip_if) {
            _ if human => Executor::Decision,
            (_, Some(call)) if step.kind == Kind::Skip => Executor::Tool(call.clone()),
            (Work::Tool(call), _) if !triage => Executor::Tool(call.clone()),
            (Work::Agent { agent, .. }, _) if !triage => {
                Executor::Agent(self.candidate(stage, key, &input, agent, desk)?)
            }
            _ if step.errors > RETRY_MINUTES.len() => Executor::Decision,
            _ => (self.candidate(stage, key, &input, "triage", desk))
                .map_or(Executor::Decision, Executor::Agent),
        };
        if executor == Executor::Decision && !human {
            input.ask = Some(triage_ask(stage));
        }
        let run = self.reserve(
            (&stage.id, key),
            step.kind,
            digest,
            input,
            executor,
            step.target,
        );
        self.runs
            .last_mut()
            .into_iter()
            .for_each(|run| run.owner = desk.owner);
        Ok(run)
    }

    pub(super) fn reserve(
        &mut self,
        (stage, key): (&str, &str),
        kind: Kind,
        digest: &str,
        input: Input,
        executor: Executor,
        target: Option<Uuid>,
    ) -> Uuid {
        let attempts = self.runs.iter().filter(|run| run.at(stage, key));
        let tool = match &executor {
            Executor::Tool(call) => self.tools.get(&call.tool),
            Executor::Agent(candidate) => candidate
                .lane
                .as_ref()
                .and_then(|lane| self.tools.get(lane)),
            Executor::Decision => None,
        };
        let work = self.definition.stage(stage).filter(|_| kind == Kind::Work);
        let run = Run {
            id: Uuid::new_v4(),
            item_uid: self.item_uid,
            pipeline_revision_id: self.revision_id,
            stage_id: stage.to_owned(),
            instance_key: key.to_owned(),
            attempt: attempts.map(|run| run.attempt).max().unwrap_or(0) + 1,
            kind,
            target_run_id: target,
            owner: Owner::Server,
            input_digest: digest.to_owned(),
            estimate_usd: work.and_then(|stage| self.price(stage, input.element.as_ref())),
            input,
            resource: tool.and_then(|tool| tool.resource.clone()),
            executor,
            control_epoch: self.control_epoch,
            state: State::Reserved,
            node_id: None,
            evidence: json!({}),
            handle: None,
            resource_held: false,
            batch_id: None,
            cost_usd: None,
            outcome: None,
            outputs: None,
            picked: None,
            accepted_by: None,
            revoked_at: None,
            verdict: None,
            failures: None,
            check_after: None,
            deadline_at: None,
            reserved_at: self.now,
            started_at: None,
            settled_at: None,
        };
        let id = run.id;
        self.runs.push(run);
        id
    }

    pub fn plan(&mut self, desk: &Desk) -> Plan {
        let board = self.apply();
        let escalations = self.escalations(&board);
        let failed = (self.runs.iter())
            .any(|run| run.outcome == Some(Outcome::Stopped) && run.revoked_at.is_none());
        let mut plan = Plan::default();
        for index in 0..self.runs.len() {
            let run = &self.runs[index];
            if run.open() && (failed || self.stale(&board, &escalations, run)) {
                if run.state == State::Reserved || run.executor == Executor::Decision {
                    self.close(index, Outcome::Superseded);
                } else {
                    plan.cancel.push(run.id);
                }
            }
        }
        let stages: Vec<Stage> = self.definition.stages.clone();
        let places = || {
            (stages
                .iter()
                .filter(|stage| !failed && board.keys.contains_key(&stage.id)))
            .flat_map(|stage| {
                let keys = board.keys[&stage.id].iter().flatten();
                keys.map(move |key| (stage, &**key))
            })
        };
        let mut starts = Vec::new();
        for (stage, key) in places() {
            match self.next(&board, &escalations, stage, key) {
                Next::Idle => {}
                Next::Wait(reason, until) => plan.waiting.push(Waiting {
                    stage: stage.id.clone(),
                    key: key.to_owned(),
                    reason,
                    until,
                }),
                Next::Start(step) => starts.push((stage, key, step)),
            }
        }
        let mine = |stage: &Stage, key: &str| {
            desk.owners.get(&stage.id).copied().unwrap_or_default() == desk.owner
                && desk.only.is_none_or(|only| only == (&*stage.id, key))
        };
        let paid = (starts.iter()).any(|(stage, key, step)| {
            step.kind == Kind::Work && mine(stage, key) && self.price(stage, None).is_some()
        });
        let funded = self.fund(&board, paid, &mut plan);
        for (stage, key, step) in starts {
            if !mine(stage, key) {
                plan.shadow.push((stage.id.clone(), key.to_owned()));
                continue;
            }
            let slot = &board.slots[&(stage.id.clone(), key.to_owned())];
            let input = slot.input.clone().unwrap_or_default();
            match self.begin((stage, key), step, input, &slot.digest, funded, desk) {
                Ok(run) => plan.reserved.push(run),
                Err(reason) => plan.waiting.push(Waiting {
                    stage: stage.id.clone(),
                    key: key.to_owned(),
                    reason,
                    until: None,
                }),
            }
        }
        let done = stages.iter().all(|stage| board.complete(&stage.id));
        let open = |human: bool| {
            let mut runs = self.runs.iter().filter(|run| run.open());
            runs.any(|run| (run.executor == Executor::Decision) == human)
        };
        let released = self.definition.release_after.as_ref();
        plan.released = released.map_or(done, |stage| board.complete(stage));
        let human = |waiting: &Waiting| matches!(waiting.reason, "budget" | "judging");
        plan.status = if failed {
            ItemStatus::Failed
        } else if done {
            ItemStatus::Done
        } else if open(true) && !open(false) && plan.waiting.iter().all(human) {
            ItemStatus::NeedsDecision
        } else {
            ItemStatus::Running
        };
        let quiet = !open(true) && !open(false) && plan.waiting.is_empty();
        if plan.status == ItemStatus::Running && quiet && plan.shadow.is_empty() {
            plan.waiting.push(Waiting {
                stage: self.board_stage(&board).unwrap_or_default(),
                key: String::new(),
                reason: "stuck",
                until: None,
            });
        }
        plan
    }

    pub fn board_stage(&self, board: &Board) -> Option<String> {
        let mut stages = self.definition.stages.iter();
        let left = stages.find(|stage| !board.complete(&stage.id));
        left.map(|stage| stage.id.clone())
    }

    pub fn stages(&self, board: &Board) -> Vec<StageView> {
        let mut views = Vec::new();
        for stage in &self.definition.stages {
            for key in board.keys.get(&stage.id).into_iter().flatten().flatten() {
                let latest = self.runs.iter().rev().find(|run| run.at(&stage.id, key));
                let state = match latest {
                    _ if board.passed(&stage.id, key) => json!("passed"),
                    Some(run) => run
                        .outcome
                        .map_or(json!(run.state), |outcome| json!(outcome)),
                    None => json!("waiting"),
                };
                views.push(StageView {
                    id: stage.id.clone(),
                    key: key.clone(),
                    state,
                    attempt: latest.map_or(0, |run| self.round(run)),
                    run_id: latest.map(|run| run.id),
                    thread: latest.and_then(|run| run.evidence.get("thread_id").cloned()),
                });
            }
        }
        views
    }
}

fn refs(run: &Run, pick: Option<&str>) -> Vec<Ref> {
    let drafts = run.outputs.iter().flatten();
    let chosen = drafts.filter(|draft| pick.is_none_or(|pick| pick == draft.name));
    (chosen.flat_map(|draft| &draft.outputs))
        .map(|(output, artifact)| Ref {
            stage: run.stage_id.clone(),
            key: run.instance_key.clone(),
            output: output.clone(),
            hash: artifact.hash.clone(),
            run_id: run.id,
        })
        .collect()
}

pub(super) fn triage_ask(stage: &Stage) -> Ask {
    Ask {
        question: format!("{} 실행이 멈췄습니다. 어떻게 할까요?", stage.name),
        options: vec![
            plain_option("retry", "다시 시도"),
            plain_option("stop", "중단"),
        ],
        ..Ask::default()
    }
}
