use std::collections::BTreeMap;

use serde_json::Value;

use super::board::{Board, Case};
use super::definition::{Stage, option};
use super::run::{Ask, Run};

const MARGIN: f64 = 1.25;

impl Case {
    pub(super) fn price(&self, stage: &Stage, element: Option<&Value>) -> Option<f64> {
        let price = self.tools.get(&stage.tool()?.tool)?.paid.as_ref()?;
        let amount = match &price.per {
            Some(field) => element.and_then(|element| element[field].as_f64()),
            None => Some(1.0),
        };
        let whole = self.definition.budget_usd.unwrap_or_default();
        Some(amount.map_or(whole, |amount| price.usd * stage.drafts() as f64 * amount))
    }

    pub fn spent_usd(&self) -> f64 {
        let begun = self.runs.iter().filter(|run| run.started_at.is_some());
        begun
            .filter_map(|run| run.cost_usd.or(run.estimate_usd))
            .sum()
    }

    fn needed_usd(&self, board: &Board) -> BTreeMap<&str, f64> {
        let mut needed = BTreeMap::new();
        let mut add = |stage, usd: Option<f64>| {
            if let Some(usd) = usd {
                *needed.entry(stage).or_insert(0.0) += usd;
            }
        };
        let costly = |run: &&Run| run.open() || run.started_at.is_some();
        for run in self.runs.iter().filter(costly) {
            add(&*run.stage_id, run.cost_usd.or(run.estimate_usd));
        }
        for stage in &self.definition.stages {
            for (key, slot) in board.slots(&stage.id).into_iter().flatten() {
                let counted =
                    |run: &Run| run.at(&stage.id, key) && run.open() && run.estimate_usd.is_some();
                let left = slot.made.is_none() && !slot.exempt;
                if left && !self.runs.iter().any(counted) {
                    add(&stage.id, self.price(stage, slot.element.as_ref()));
                }
            }
        }
        needed
    }

    pub(super) fn budget(&self, board: &Board) -> Option<Ask> {
        let needed = self.needed_usd(board);
        let need: f64 = needed.values().sum();
        let covers = |cap: Option<f64>| cap.is_some_and(|cap| need <= cap + 1e-6);
        if covers(self.cap_usd) || covers(self.paid_cap_usd) {
            return None;
        }
        let item = (need * MARGIN).ceil().max(1.0);
        let mut caps = BTreeMap::from([("item".to_owned(), item)]);
        let mut options = vec![option("item", format!("이번 일감만 {item}달러까지"))];
        if let Some(usd) = self.definition.budget_usd.filter(|usd| *usd >= need) {
            caps.insert("project".to_owned(), usd);
            options.push(option("project", format!("앞으로 일감마다 {usd}달러까지")));
        }
        options.push(option("stop", "중단"));
        let listed = needed.iter().map(|(by, usd)| format!("{by} {usd:.2}"));
        let listed = listed.collect::<Vec<_>>().join(", ");
        Some(Ask {
            question: format!("예상 금액은 {need:.2}달러입니다: {listed}"),
            options,
            caps,
            ..Ask::default()
        })
    }
}
