use std::collections::BTreeSet;

use serde_json::json;
use uuid::Uuid;

use super::board::{Case, Merged};
use super::definition::Stage;
use super::run::{Kind, Outcome, Run};

const MARK: &str = "merged_outside";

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

    fn rebuilds(&self, merged: &Merged<'_>, run: &Run) -> bool {
        let mut kept = merged.runs.iter().map(|index| &self.runs[*index]);
        kept.any(|old| old.beside(run) && old.attempt <= run.attempt)
    }

    pub(super) fn adopt_merge(&mut self) {
        let Some((landed, merged)) = self.adoptable() else {
            return;
        };
        let left = |(index, run): (usize, &Run)| {
            let newer = !merged.runs.contains(&index) && self.rebuilds(&merged, run);
            (newer && run.ended(Outcome::Passed)).then_some(index)
        };
        let left: Vec<_> = self.runs.iter().enumerate().filter_map(left).collect();
        let merge = self.definition.release_after.clone().unwrap_or_default();
        let restart = (merge.clone(), String::new(), self.last(&merge, ""));
        for index in left {
            self.runs[index].outcome = Some(Outcome::Superseded);
        }
        let run = &mut self.runs[landed];
        run.evidence[MARK] = json!(true);
        run.verdict.get_or_insert_default().restarts.push(restart);
    }

    fn adoptable(&self) -> Option<(usize, Merged<'_>)> {
        let known = |run: &Run| self.merged.contains(&run.id);
        let landed = self.runs.iter().rposition(known)?;
        let merge = self.merge_stage()?;
        let merged = self.merged_at(landed)?;
        let merges = |run: &Run| {
            let mut refs = run.input.refs.iter();
            let mine = run.kind == Kind::Work && run.stage_id == merge.id;
            let kept = [Outcome::Passed, Outcome::Rejected].map(|by| run.ended(by));
            let used = mine && refs.any(|by| self.merged.contains(&by.run_id));
            used && (run.open() || kept.contains(&true))
        };
        let settled = |run: &Run| {
            let told = known(run) && !run.evidence[MARK].is_null();
            told || merges(run) || run.sent_back_by_person() && self.rebuilds(&merged, run)
        };
        if self.runs.iter().any(settled) {
            return None;
        }
        let board = self.board_after(&merged);
        board.slot(&merge.id, "")?.input.as_ref()?;
        Some((landed, merged))
    }

    pub(super) fn rejoin_merge(&mut self) {
        let left = |run: &Run| run.evidence[MARK] == false;
        let landed = self.runs.iter().position(left);
        let merged = landed.and_then(|landed| Some((landed, self.merged_at(landed)?)));
        let Some((landed, merged)) = merged else {
            return;
        };
        let ahead = |from: Option<Uuid>| {
            let mut runs = self.runs.iter().filter(|run| Some(run.id) == from);
            runs.any(|by| merged.stages.contains(&*by.stage_id))
        };
        let runs = merged.runs.iter().map(|index| &self.runs[*index]);
        let mut failures = runs.flat_map(|run| run.failures.iter().flatten());
        let kept = failures.all(|failure| ahead(failure.from));
        self.runs[landed].evidence[MARK] = json!(kept);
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
