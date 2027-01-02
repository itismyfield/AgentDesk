use std::collections::BTreeSet;

use uuid::Uuid;

use super::board::{Board, Case};
use super::definition::Stage;
use super::run::{Failure, Kind, Outcome, Run};
use super::verdict::Refusal;

impl Case {
    pub(super) fn apply(&mut self) -> Board {
        loop {
            let merged = self.merged_outside();
            let mut board = self.board_after(&merged);
            let mut strikes = self.sent_back();
            let mut appeals = Vec::new();
            for (index, run) in self.runs.iter().enumerate() {
                let reset = || self.reset(&run.stage_id, &run.instance_key);
                if !run.ended(Outcome::Failed) || run.attempt <= reset() {
                    continue;
                }
                let stage = self.definition.stage(&run.stage_id);
                let acts = stage.is_some_and(|stage| stage.judges().is_none());
                let slot = board.slot(&run.stage_id, &run.instance_key);
                let current = slot.is_some_and(|slot| slot.failing == Some(index));
                let mut accepted = BTreeSet::new();
                let mut again = false;
                for (failure, target, seen) in self.blamed(run) {
                    again |= target == run.stage_id;
                    let Some(seen) = seen else {
                        continue;
                    };
                    let old = &self.runs[seen];
                    let merging = Some(&run.stage_id) == self.definition.release_after.as_ref();
                    if current && merging && merged.runs.contains(&seen) {
                        accepted.insert(old.id);
                        continue;
                    }
                    let same = |made: &usize| self.runs[*made].products().eq(old.products());
                    let made = board.made(target, &old.instance_key);
                    let made = made.filter(|made| current && same(made));
                    let sent = acts && old.failures.iter().flatten().any(|by| by == failure);
                    let made = made.filter(|made| !sent || *made == seen);
                    if let Some(made) = made.filter(|made| self.runs[*made].accepted()) {
                        accepted.insert(self.runs[made].id);
                    } else {
                        again = true;
                        strikes.extend(made.map(|made| (made, failure.clone())));
                    }
                    if old.ended(Outcome::Rejected) {
                        strikes.push((seen, failure.clone()));
                    }
                }
                if current && !again {
                    appeals.push((run.stage_id.clone(), run.instance_key.clone(), accepted));
                }
            }
            let mut fresh = false;
            for (run, failure) in strikes {
                let from = failure.from;
                if self.strike(run, failure) {
                    fresh = true;
                    self.reopen_merge(run, from);
                }
            }
            if fresh {
                continue;
            }
            for (stage, key, accepted) in appeals {
                let judged = self.definition.stage(&stage).and_then(Stage::judges);
                if let Some(slot) = board.slot_mut(judged.unwrap_or(&stage), &key) {
                    slot.appeal.get_or_insert_default().extend(accepted);
                }
            }
            return board;
        }
    }

    pub(super) fn strike(&mut self, index: usize, failure: Failure) -> bool {
        let run = &mut self.runs[index];
        let failures = run.failures.get_or_insert_default();
        let fresh = !failures.contains(&failure);
        if fresh {
            failures.push(failure);
        }
        run.outcome.replace(Outcome::Rejected) != Some(Outcome::Rejected) || fresh
    }

    pub(super) fn rerun(&mut self, stage: &str, key: &str) -> Result<Uuid, Refusal> {
        let refused = || Refusal::new("nothing_to_redo", stage);
        let tool = self.definition.stage(stage).and_then(Stage::tool);
        let last = |run: &Run| run.at(stage, key) && run.worked();
        let last = self.runs.iter().rposition(last).filter(|_| tool.is_some());
        let failed = last.filter(|last| self.runs[*last].ended(Outcome::Failed));
        let failed = failed.ok_or_else(refused)?;
        let mut next = self.clone();
        next.take_back(failed);
        for index in 0..next.runs.len() {
            let run = &next.runs[index];
            if run.at(stage, key) && run.open() && run.kind == Kind::Limit {
                next.close(index, Outcome::Superseded);
            }
        }
        let restart = (stage.to_owned(), key.to_owned(), next.last(stage, key));
        let run = &mut next.runs[failed];
        run.verdict.get_or_insert_default().restarts.push(restart);
        let id = run.id;
        let board = next.board();
        let slot = board.slot(stage, key).ok_or_else(refused)?;
        if slot.input.is_none() || slot.made.is_some() {
            return Err(refused());
        }
        *self = next;
        Ok(id)
    }

    fn take_back(&mut self, failed: usize) {
        let failed = self.runs[failed].clone();
        let mine = self.runs.iter().filter(|run| run.beside(&failed));
        let mine: BTreeSet<_> = mine.map(|run| Some(run.id)).collect();
        let mut kept = BTreeSet::new();
        for run in self.runs.iter_mut().rev() {
            let (stage, key) = (run.stage_id.clone(), run.instance_key.clone());
            let place = (stage, key, run.input_digest.clone());
            let blames = |failure: &Failure| failure.from == Some(failed.id);
            let blamed = run.ended(Outcome::Rejected) && !run.accepted();
            let blamed = blamed && run.failures.iter().flatten().any(blames);
            let alive = run.ended(Outcome::Passed) || run.accepted();
            if !(alive || blamed) || !kept.insert(place) || alive {
                continue;
            }
            let failures = run.failures.get_or_insert_default();
            failures.retain(|failure| !mine.contains(&failure.from));
            if failures.is_empty() {
                run.outcome = Some(Outcome::Passed);
            }
        }
        self.rejoin_merge();
    }

    pub(super) fn repeated(&self, run: &Run) -> Option<Failure> {
        let twin = |old: &&Run| {
            let same = old.products().eq(run.products());
            let same = same && old.input_digest == run.input_digest;
            same && old.beside(run) && old.ended(Outcome::Rejected)
        };
        let failed = self.runs.iter().filter(|run| run.ended(Outcome::Failed));
        let failed: Vec<_> = failed.map(|run| Some(run.id)).collect();
        self.runs.iter().filter(twin).find_map(|twin| {
            let redone = |failure: &&Failure| !failed.contains(&failure.from);
            let mut failure = twin.failures.iter().flatten().find(redone)?.clone();
            failure.from = Some(twin.id);
            Some(failure)
        })
    }

    fn blamed<'a>(&'a self, run: &'a Run) -> Vec<(&'a Failure, &'a str, Option<usize>)> {
        let definition = &self.definition;
        let stage = definition.stage(&run.stage_id);
        let Some(stage) = stage.filter(|_| run.ended(Outcome::Failed)) else {
            return Vec::new();
        };
        let ancestors = self.ancestors(&run.input);
        let mut blamed = Vec::new();
        for failure in run.failures.iter().flatten() {
            let Some(target) = stage.on_fail.get(&failure.class) else {
                continue;
            };
            let maker = definition.stage(target);
            let each = maker.and_then(|maker| definition.each(maker));
            let own = [each.map_or("", |_| &run.instance_key).to_owned()];
            let spread = definition.listed(stage, target);
            for key in if spread { &failure.keys[..] } else { &own[..] } {
                let mut seen = ancestors.iter().rev().copied();
                let seen = seen.find(|seen| self.runs[*seen].at(target, key));
                blamed.push((failure, &**target, seen));
            }
        }
        blamed
    }
}
