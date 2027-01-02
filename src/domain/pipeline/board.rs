use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::definition::{Definition, Stage, Tool, digest, elements};
use super::run::{Draft, Executor, Input, Outcome, Ref, Run, Spec, State};

pub const SPLIT: &str = "split";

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
    pub merged: Vec<Uuid>,
    pub now: DateTime<Utc>,
}

#[derive(Debug, Default)]
pub(super) struct Slot {
    pub element: Option<Value>,
    pub input: Option<Input>,
    pub digest: String,
    pub made: Option<usize>,
    pub failing: Option<usize>,
    pub exempt: bool,
    pub appeal: Option<BTreeSet<Uuid>>,
    pub screen: Option<super::run::ScreenRequest>,
}

#[derive(Default)]
pub(super) struct Merged<'a> {
    pub stages: BTreeSet<&'a str>,
    pub runs: BTreeSet<usize>,
}

#[derive(Debug, Default)]
pub struct Board(BTreeMap<String, Option<BTreeMap<String, Slot>>>);

impl Board {
    pub fn single_input(&self, stage: &str) -> Option<(&str, &Input)> {
        let slots = self.slots(stage)?;
        let slot = (slots.len() == 1).then(|| slots.get(""))??;
        let input = slot.input.as_ref()?;
        (!slot.digest.is_empty()).then_some((slot.digest.as_str(), input))
    }

    pub(super) fn slots(&self, stage: &str) -> Option<&BTreeMap<String, Slot>> {
        self.0.get(stage)?.as_ref()
    }

    pub(super) fn slot(&self, stage: &str, key: &str) -> Option<&Slot> {
        self.slots(stage)?.get(key)
    }

    pub(super) fn made(&self, stage: &str, key: &str) -> Option<usize> {
        self.slot(stage, key)?.made
    }

    pub(super) fn slot_mut(&mut self, stage: &str, key: &str) -> Option<&mut Slot> {
        self.0.get_mut(stage)?.as_mut()?.get_mut(key)
    }
}

impl Case {
    pub(super) fn outside_level(&self, stage: &Stage) -> bool {
        let excluded = |by: &Stage| {
            let Some(levels) = &by.level else {
                return false;
            };
            let holds = |run: &&Run| {
                let asking = run.open() && run.executor == Executor::Decision;
                asking || run.worked() || run.started_at.is_some()
            };
            let mut held = self.runs.iter().filter(holds).map(|run| &run.stage_id);
            let matches = self
                .level
                .as_ref()
                .is_some_and(|level| levels.contains(level));
            !held.clone().any(|id| id == &by.id)
                && (!matches || held.any(|id| by.successors.contains(id)))
        };
        let judged = stage.judges().and_then(|id| self.definition.stage(id));
        excluded(stage) || judged.is_some_and(excluded)
    }

    pub fn skipped(&self, stage: &Stage) -> bool {
        let maker = self.definition.made_by(stage);
        let optional = maker.filter(|maker| maker.optional());
        optional.is_some_and(|maker| {
            let handed = || !self.definition.before_split.contains(&maker.id);
            let manual =
                self.spec.skip.contains(&maker.id) && !self.definition.screen_locked(maker);
            manual || handed() && self.split().is_some()
        }) || self.outside_level(stage)
    }

    pub fn split(&self) -> Option<&Run> {
        let stage = self.definition.splitter()?;
        let kept = |run: &&Run| run.ended(Outcome::Passed) || run.accepted();
        let mut runs = self.runs.iter().rev().filter(|run| run.at(&stage.id, ""));
        runs.find(kept).filter(|run| run.evidence[SPLIT].is_array())
    }

    pub fn to_split(&self) -> Option<(&Run, &Draft)> {
        let stage = self.definition.splitter()?;
        let board = self.board();
        let (run, draft) = self.chosen(&board, stage, "")?;
        let ready = run.evidence[SPLIT].is_null() && self.passed(&board, stage, "");
        ready.then_some((run, draft))
    }

    pub fn children(&self) -> BTreeSet<&str> {
        let split = self.runs.iter().map(|run| &run.evidence[SPLIT]);
        let listed = split.filter_map(Value::as_array).flatten();
        listed.filter_map(Value::as_str).collect()
    }

    pub fn resplit(&mut self) {
        let Some(id) = self.split().map(|run| run.id) else {
            return;
        };
        let stage = self.definition.splitter().map(|stage| stage.id.clone());
        let made = stage.and_then(|stage| self.board().made(&stage, ""));
        if made.is_none_or(|made| self.runs[made].id != id) {
            self.supersede(|run| run.id == id);
        }
    }

    pub fn split_into(&mut self, id: Uuid, children: &[String]) {
        let before = &self.definition.before_split;
        let stages = self.definition.stages.iter();
        let later = stages.filter(|stage| !before.contains(stage.judges().unwrap_or(&stage.id)));
        let later: BTreeSet<_> = later.map(|stage| stage.id.clone()).collect();
        self.supersede(|run| later.contains(&run.stage_id));
        for run in self.runs.iter_mut().filter(|run| run.id == id) {
            run.evidence[SPLIT] = serde_json::json!(children);
        }
    }

    fn supersede(&mut self, left: impl Fn(&Run) -> bool) {
        let kept = |run: &&mut Run| run.ended(Outcome::Passed) || run.accepted();
        for run in self.runs.iter_mut().filter(|run| left(run)).filter(kept) {
            run.revoked_at = run.accepted_by.map(|_| self.now);
            run.outcome = Some(Outcome::Superseded);
        }
    }

    pub fn board(&self) -> Board {
        self.board_after(&self.merged_outside())
    }

    pub(super) fn board_after(&self, merged: &Merged<'_>) -> Board {
        let mut board = Board::default();
        for index in &self.definition.order {
            let stage = &self.definition.stages[*index];
            if self.skipped(stage) {
                continue;
            }
            let instances = self.instances(&board, stage).map(|instances| {
                let slots = instances.into_iter().map(|(key, element)| {
                    let slot = if merged.stages.contains(&*stage.id) {
                        let mut runs = merged.runs.iter().rev().copied();
                        Slot {
                            element: element.cloned(),
                            made: runs.find(|run| self.runs[*run].at(&stage.id, &key)),
                            exempt: true,
                            ..Slot::default()
                        }
                    } else {
                        self.examine(&board, stage, &key, element)
                    };
                    (key, slot)
                });
                slots.collect()
            });
            board.0.insert(stage.id.clone(), instances);
        }
        board
    }

    fn instances(&self, board: &Board, stage: &Stage) -> Option<Vec<(String, Option<&Value>)>> {
        let Some((source, output)) = self.definition.each(stage) else {
            return Some(vec![(String::new(), None)]);
        };
        let source = self.definition.stage(source)?;
        let (_, draft) = self.chosen(board, source, "")?;
        let listed = elements(draft.outputs.get(output)?.value.as_ref()?)?;
        let listed = listed.into_iter().map(|(key, scene)| (key, Some(scene)));
        self.passed(board, source, "").then(|| listed.collect())
    }

    fn examine(&self, board: &Board, stage: &Stage, key: &str, element: Option<&Value>) -> Slot {
        let judged = stage.judges().and_then(|id| board.made(id, key));
        let mut slot = Slot {
            element: element.cloned(),
            exempt: !self.definition.screen_judge(stage)
                && judged.is_some_and(|run| self.runs[run].accepted()),
            ..Slot::default()
        };
        if slot.exempt {
            return slot;
        }
        slot.input = self.input(board, stage, key, &slot);
        let Some(input) = &slot.input else {
            return slot;
        };
        if self.screen_needed(stage) {
            let Some(request) = self.screen_request(board, stage, key, input) else {
                slot.input = None;
                return slot;
            };
            slot.exempt = self.screen_exempt(stage, &request);
            slot.screen = Some(request);
        }
        let (refs, names) = (&input.refs, &input.candidates);
        let refs = refs.iter().map(|r| (&r.stage, &r.key, &r.output, &r.hash));
        let spec = (&self.spec.body, &self.spec.acceptance, &self.spec.input);
        let spec = stage.role().map(|_| digest(&spec));
        slot.digest = digest(&(&stage.digest, refs.collect::<Vec<_>>(), names, spec));
        if self.definition.screen_judge(stage) || slot.screen.is_some() {
            slot.digest = digest(&(
                &slot.digest,
                self.revision_id,
                &self.definition.screen_check,
                &slot.screen,
                &input.refs,
            ));
        }
        if slot.exempt {
            slot.input = None;
            return slot;
        }
        let reset = self.reset(&stage.id, key);
        let mine = |run: &Run| run.at(&stage.id, key) && run.input_digest == slot.digest;
        for (index, run) in self.runs.iter().enumerate().filter(|(_, run)| mine(run)) {
            if self.definition.screen_judge(stage)
                && matches!(run.kind, super::run::Kind::Work | super::run::Kind::Skip)
                && !run.voided()
            {
                slot.made = None;
            }
            if !self.definition.screen_judge(stage) && run.accepted() {
                (slot.made, slot.failing) = (Some(index), None);
                break;
            }
            (slot.made, slot.failing) = match run.outcome {
                Some(Outcome::Passed)
                    if !self.definition.screen_judge(stage) || run.revoked_at.is_none() =>
                {
                    (Some(index), None)
                }
                _ if slot.made.is_some() => continue,
                Some(Outcome::Failed) if run.attempt > reset => (None, Some(index)),
                Some(Outcome::Failed | Outcome::Rejected) => (None, None),
                _ => continue,
            };
        }
        slot
    }

    fn input(&self, board: &Board, stage: &Stage, key: &str, slot: &Slot) -> Option<Input> {
        let definition = &self.definition;
        let mut input = Input {
            element: slot.element.clone(),
            ..Input::default()
        };
        if let Some((source, output)) = definition.each(stage) {
            input.refs.push(Ref {
                stage: source.to_owned(),
                key: key.to_owned(),
                output: output.to_owned(),
                hash: digest(slot.element.as_ref()?),
                run_id: self.runs[board.made(source, "")?].id,
            });
        }
        if let Some(judged) = stage.judges() {
            let made = &self.runs[board.made(judged, key)?];
            for draft in made.outputs.iter().flatten() {
                input.refs.extend(made.refs(draft));
                input.candidates.push(draft.name.clone());
            }
        }
        for need in definition.needs(stage) {
            let need = definition.stage(need)?;
            if self.skipped(need) {
                continue;
            }
            let maker = definition.made_by(need)?;
            for key in self.feeding(board, need, stage, key)? {
                if stage.judges() == Some(&*maker.id) {
                    let verdict = self.runs[board.made(&need.id, key)?].verdict.as_ref();
                    let passing = verdict.map_or(&[][..], |verdict| &verdict.passing);
                    let candidates = &mut input.candidates;
                    candidates.retain(|name| passing.is_empty() || passing.contains(name));
                } else {
                    let (made, draft) = self.chosen(board, maker, key)?;
                    input.refs.extend(made.refs(draft));
                }
            }
        }
        input.refs.sort();
        input.refs.dedup();
        Some(input)
    }

    fn feeding<'b>(
        &self,
        board: &'b Board,
        from: &Stage,
        to: &Stage,
        key: &str,
    ) -> Option<Vec<&'b str>> {
        let same = self.definition.each(from) == self.definition.each(to);
        let keys = board.slots(&from.id)?.keys().map(String::as_str);
        let keys: Vec<_> = keys.filter(|from| !same || *from == key).collect();
        let passed = keys.iter().all(|key| self.passed(board, from, key));
        passed.then_some(keys)
    }

    pub(super) fn chosen(&self, board: &Board, maker: &Stage, key: &str) -> Option<(&Run, &Draft)> {
        let made = &self.runs[board.made(&maker.id, key)?];
        let picker = self.definition.picker(maker).filter(|_| !made.accepted());
        let picked = match picker {
            Some(picker) => &self.runs[board.made(&picker.id, key)?].picked,
            None => &made.picked,
        };
        let mut drafts = made.outputs.iter().flatten();
        let single = maker.drafts() == 1;
        let draft = drafts.find(|draft| single || picked.as_ref() == Some(&draft.name))?;
        Some((made, draft))
    }

    pub(super) fn passed(&self, board: &Board, stage: &Stage, key: &str) -> bool {
        let Some(slot) = board.slot(&stage.id, key) else {
            return false;
        };
        let Some(made) = slot.made.filter(|_| !slot.exempt) else {
            return slot.exempt;
        };
        let made = &self.runs[made];
        let definition = &self.definition;
        let judges = definition
            .judges_of(stage)
            .filter(|judge| !made.accepted() || definition.screen_judge(judge));
        let early = definition
            .early(stage)
            .filter(|need| stage.maker().is_some() && !self.skipped(need))
            .filter_map(|judge| definition.made_by(judge));
        let mut others = judges.chain(early).filter(|other| !self.skipped(other));
        others.all(|other| self.feeding(board, other, stage, key).is_some())
    }

    pub(super) fn complete(&self, board: &Board, stage: &Stage) -> bool {
        let slots = board.slots(&stage.id);
        self.skipped(stage)
            || slots.is_some_and(|slots| slots.keys().all(|key| self.passed(board, stage, key)))
    }

    pub(super) fn reset(&self, stage: &str, key: &str) -> i32 {
        let verdicts = self.runs.iter().filter_map(|run| run.verdict.as_ref());
        let restarts = verdicts.flat_map(|verdict| &verdict.restarts);
        let mine = restarts.filter(|(at, instance, _)| at == stage && instance == key);
        mine.map(|(_, _, attempt)| *attempt).max().unwrap_or(0)
    }

    pub(super) fn last(&self, stage: &str, key: &str) -> i32 {
        let mine = self.runs.iter().filter(|run| run.at(stage, key));
        mine.map(|run| run.attempt).max().unwrap_or(0)
    }

    pub(super) fn ancestors(&self, input: &Input) -> BTreeSet<usize> {
        let mut found = BTreeSet::new();
        let mut open: Vec<Uuid> = input.refs.iter().map(|r| r.run_id).collect();
        while let Some(id) = open.pop() {
            let index = self.runs.iter().position(|run| run.id == id);
            if let Some(index) = index.filter(|index| found.insert(*index)) {
                open.extend(self.runs[index].input.refs.iter().map(|r| r.run_id));
            }
        }
        found
    }

    pub(super) fn close(&mut self, index: usize, outcome: Outcome) {
        let run = &mut self.runs[index];
        run.state = State::Settled;
        run.outcome = Some(outcome);
        run.settled_at = Some(self.now);
        run.resource_held = false;
        run.leave_session_line();
        let id = run.id;
        let watches = |run: &Run| run.open() && run.target_run_id == Some(id);
        if let Some(watcher) = self.runs.iter().position(watches) {
            self.close(watcher, Outcome::Superseded);
        }
    }
}
