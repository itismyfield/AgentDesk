use std::collections::BTreeSet;

use super::board::{Board, Case};
use super::definition::Stage;
use super::run::{Failure, Outcome, Run};

impl Case {
    pub(super) fn apply(&mut self) -> Board {
        loop {
            let merged = self.merged_outside();
            let mut board = self.board_after(&merged);
            let mut strikes = self.sent_back();
            let mut appeals = Vec::new();
            for (index, run) in self.runs.iter().enumerate() {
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
