use std::collections::BTreeSet;

use serde_json::json;
use uuid::Uuid;

use super::board::Case;
use super::definition::Stage;
use super::run::{Kind, Outcome, Run};

const MARK: &str = "merged_outside";

#[derive(Default)]
pub(super) struct Merged<'a> {
    pub stages: BTreeSet<&'a str>,
    pub runs: BTreeSet<usize>,
}

impl Case {
    fn merge_stage(&self) -> Option<&Stage> {
        let id = self.definition.release_after.as_ref()?;
        let stage = self.definition.stage(id)?;
        (stage.tool().is_some() && !self.skipped(stage)).then_some(stage)
    }

    fn merged_at(&self, landed: usize) -> Option<Merged<'_>> {
        let definition = &self.definition;
        let mut stages = BTreeSet::new();
        let mut open = Vec::from_iter(definition.needs(self.merge_stage()?));
        while let Some(id) = open.pop() {
            let Some(stage) = definition.stage(id).filter(|_| stages.insert(id)) else {
                continue;
            };
            open.extend(definition.needs(stage));
            open.extend(stage.judges());
            open.extend(definition.judges_of(stage).map(|by| &*by.id));
        }
        let mut runs = self.ancestors(&self.runs[landed].input);
        runs.insert(landed);
        let ahead = stages.contains(&*self.runs[landed].stage_id);
        ahead.then_some(Merged { stages, runs })
    }

    pub(super) fn merged_outside(&self) -> Merged<'_> {
        let marked = |run: &Run| run.evidence[MARK] == true;
        let landed = self.runs.iter().position(marked);
        let merged = landed.and_then(|landed| self.merged_at(landed));
        merged.unwrap_or_default()
    }

    pub(super) fn adopt_merge(&mut self) {
        let Some((landed, restart, left)) = self.adoptable() else {
            return;
        };
        let run = &mut self.runs[landed];
        run.evidence[MARK] = json!(true);
        run.verdict.get_or_insert_default().restarts.push(restart);
        for index in left {
            self.runs[index].outcome = Some(Outcome::Superseded);
        }
    }

    fn adoptable(&self) -> Option<(usize, (String, String, i32), Vec<usize>)> {
        let known = |run: &Run| self.merged.contains(&run.id);
        let landed = self.runs.iter().rposition(known)?;
        let merge = self.merge_stage()?;
        let settled = |run: &Run| {
            let mut refs = run.input.refs.iter();
            let merges = run.kind == Kind::Work
                && run.stage_id == merge.id
                && refs.any(|by| self.merged.contains(&by.run_id));
            known(run) && !run.evidence[MARK].is_null()
                || merges
                    && (run.open() || run.ended(Outcome::Passed) || run.ended(Outcome::Rejected))
        };
        if self.runs.iter().any(settled) {
            return None;
        }
        let merged = self.merged_at(landed)?;
        let board = self.board_after(&merged);
        board.slot(&merge.id, "")?.input.as_ref()?;
        let newer = |run: &Run| {
            let mut kept = merged.runs.iter().map(|index| &self.runs[*index]);
            run.ended(Outcome::Passed)
                && kept.any(|old| old.beside(run) && old.attempt < run.attempt)
        };
        let left = self.runs.iter().enumerate();
        let left = left.filter(|(_, run)| newer(run)).map(|(index, _)| index);
        let restart = (merge.id.clone(), String::new(), self.last(&merge.id, ""));
        Some((landed, restart, left.collect()))
    }

    pub(super) fn reopen_merge(&mut self, made: usize, from: Option<Uuid>) {
        let merged = self.merged_outside();
        let mut runs = self.runs.iter().filter(|run| Some(run.id) == from);
        let ahead = runs.any(|by| merged.stages.contains(&*by.stage_id));
        if ahead || !merged.runs.contains(&made) {
            return;
        }
        for run in &mut self.runs {
            if run.evidence[MARK] == true {
                run.evidence[MARK] = json!(false);
            }
        }
    }
}
