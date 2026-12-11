use std::collections::{BTreeMap, BTreeSet};

use super::phase::SourceId;
use super::{AttemptId, AttemptPhase, State};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub passive: usize,
    pub debt: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            passive: 1024,
            debt: 256,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Provenance {
    Attempt(AttemptId),
    BelowFloor,
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Floor {
    sources: BTreeMap<SourceId, u64>,
    closed: BTreeSet<u64>,
    through: u64,
}

impl Floor {
    pub(super) fn register(&mut self, source: &SourceId, ordinal: u64) {
        self.sources.entry(source.clone()).or_insert(ordinal);
    }

    pub(super) fn close(&mut self, ordinal: u64) -> bool {
        if ordinal <= self.through || !self.closed.insert(ordinal) {
            return false;
        }
        while self.closed.remove(&(self.through + 1)) {
            self.through += 1;
        }
        true
    }

    pub(super) fn covers(&self, ordinal: u64) -> bool {
        ordinal <= self.through
    }

    pub(super) fn covers_source(&self, source: &SourceId) -> bool {
        self.sources
            .get(source)
            .is_some_and(|ordinal| self.covers(*ordinal))
    }
}

impl Budget {
    pub(super) fn admits(&self, state: &State) -> bool {
        let debt = state
            .attempts
            .values()
            .filter(|attempt| !matches!(attempt.phase, AttemptPhase::Retired { .. }))
            .count();
        debt < self.debt
    }

    pub(super) fn prune(&self, state: &mut State) {
        let mut retired: Vec<(u64, AttemptId)> = state
            .attempts
            .iter()
            .filter(|(_, attempt)| matches!(attempt.phase, AttemptPhase::Retired { .. }))
            .map(|(id, attempt)| {
                let ordinal = attempt.phase.source().map_or(0, |source| source.ordinal);
                (ordinal, id.clone())
            })
            .collect();
        let excess = retired.len().saturating_sub(self.passive);
        retired.retain(|(ordinal, _)| state.floor.covers(*ordinal));
        retired.sort();
        for (_, id) in retired.into_iter().take(excess) {
            state.attempts.remove(&id);
            state.rows.retain(|_, owner| *owner != id);
        }
    }
}
