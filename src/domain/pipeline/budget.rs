use std::collections::BTreeMap;

use serde_json::Value;

use super::board::{Board, Case};
use super::definition::{Price, Stage, option, stop};
use super::run::{Ask, Run};

const MARGIN: f64 = 1.25;

impl Case {
    pub(super) fn paid(&self, stage: &Stage) -> Option<&Price> {
        self.tools.get(&stage.tool()?.tool)?.paid.as_ref()
    }

    pub(super) fn price(&self, stage: &Stage, element: Option<&Value>) -> Option<f64> {
        let price = self.paid(stage)?;
        let amount = match &price.per {
            Some(field) => element?[field].as_f64()?,
            None => 1.0,
        };
        let usd = price.usd * stage.drafts() as f64 * amount;
        (usd.is_finite() && usd > 0.0).then_some(usd)
    }

    pub fn spent_usd(&self) -> f64 {
        let begun = self.runs.iter().filter(|run| run.started_at.is_some());
        begun
            .filter_map(|run| run.cost_usd.or(run.estimate_usd))
            .sum()
    }

    fn needed_usd(&self, board: &Board) -> Result<BTreeMap<&str, f64>, String> {
        let mut needed = BTreeMap::new();
        for stage in &self.definition.stages {
            for (key, slot) in board.slots(&stage.id).into_iter().flatten() {
                let counted =
                    |run: &Run| run.at(&stage.id, key) && run.open() && run.estimate_usd.is_some();
                let left = slot.made.is_none() && !slot.exempt && self.paid(stage).is_some();
                if left && !self.runs.iter().any(counted) {
                    let usd = self.price(stage, slot.element.as_ref());
                    let usd = usd.ok_or_else(|| format!("{}[{key}]", stage.name))?;
                    *needed.entry(&*stage.id).or_insert(0.0) += usd;
                }
            }
        }
        if needed.is_empty() {
            return Ok(needed);
        }
        let costly = |run: &&Run| run.open() || run.started_at.is_some();
        for run in self.runs.iter().filter(costly) {
            if let Some(usd) = run.cost_usd.or(run.estimate_usd) {
                *needed.entry(&*run.stage_id).or_insert(0.0) += usd;
            }
        }
        Ok(needed)
    }

    pub(super) fn budget(&self, board: &Board) -> Option<Ask> {
        let needed = match self.needed_usd(board) {
            Ok(needed) => needed,
            Err(place) => {
                let fix = "금액을 계산할 수 없습니다. 목록을 고친 뒤 다시 계산하세요.";
                let detail = "고친 목록으로 다시 계산하고, 그래도 안 되면 다시 묻습니다.";
                let options = vec![option("retry", "다시 계산", detail), stop()];
                return Some(Ask::new(format!("{place}의 {fix}"), options));
            }
        };
        let need: f64 = needed.values().sum();
        let covers = |cap: Option<f64>| cap.is_some_and(|cap| need <= cap + 1e-6);
        if needed.is_empty() || covers(self.cap_usd) || covers(self.paid_cap_usd) {
            return None;
        }
        let item = (need * MARGIN).ceil().max(1.0);
        let mut caps = BTreeMap::from([("item".to_owned(), item)]);
        let detail = "이 일감만 이 금액까지 쓰고, 예상 금액이 넘으면 다시 묻습니다.";
        let label = format!("이번 일감만 {item}달러까지");
        let mut options = vec![option("item", label, detail)];
        if let Some(usd) = self.definition.budget_usd.filter(|usd| *usd >= need) {
            caps.insert("project".to_owned(), usd);
            let detail = "이 프로젝트의 모든 일감이 각각 이 금액까지 묻지 않고 씁니다.";
            let label = format!("앞으로 일감마다 {usd}달러까지");
            options.push(option("project", label, detail));
        }
        options.push(stop());
        let listed = needed.iter().map(|(by, usd)| {
            let name = self.definition.stage(by).map_or(*by, |stage| &*stage.name);
            format!("{name} {usd:.2}")
        });
        let listed = listed.collect::<Vec<_>>().join(", ");
        Some(Ask {
            question: format!("예상 금액은 {need:.2}달러입니다: {listed}"),
            options,
            caps,
            ..Ask::default()
        })
    }
}
