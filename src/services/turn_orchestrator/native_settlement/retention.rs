use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::phase::SourceId;
use super::{Attempt, AttemptId, AttemptPhase, State};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub passive: usize,
    pub debt: usize,
    pub passive_bytes: usize,
    pub debt_bytes: usize,
    pub candidate_bytes: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            passive: 1024,
            debt: 256,
            passive_bytes: 4 << 20,
            debt_bytes: 8 << 20,
            candidate_bytes: 12 << 20,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Provenance {
    Attempt(AttemptId),
    BelowFloor,
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Floor {
    #[serde(with = "super::store::pairs")]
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

    pub(super) fn admits(&self, ordinal: u64) -> bool {
        !self.covers(ordinal) && !self.closed.contains(&ordinal)
    }

    pub(super) fn admits_source(&self, source: &SourceId) -> bool {
        self.sources
            .get(source)
            .is_none_or(|ordinal| self.admits(*ordinal))
    }

    pub(super) fn covers_source(&self, source: &SourceId) -> bool {
        self.sources
            .get(source)
            .is_some_and(|ordinal| self.covers(*ordinal))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Obligation {
    Debt,
    Pinned,
    Compressible,
}

pub(super) fn obligation(floor: &Floor, phase: &AttemptPhase) -> Obligation {
    match phase {
        AttemptPhase::NotSent { .. } | AttemptPhase::Abandoned { .. } => Obligation::Compressible,
        AttemptPhase::Retired { .. }
            if phase
                .source()
                .is_none_or(|source| floor.covers(source.ordinal)) =>
        {
            Obligation::Compressible
        }
        AttemptPhase::Retired { .. } => Obligation::Pinned,
        _ => Obligation::Debt,
    }
}

impl Budget {
    pub(super) fn admits(&self, state: &State) -> bool {
        let held: Vec<usize> = state
            .attempts
            .iter()
            .filter(|(_, attempt)| {
                obligation(&state.floor, &attempt.phase) != Obligation::Compressible
            })
            .map(size)
            .collect();
        held.len() <= self.debt && held.iter().sum::<usize>() <= self.debt_bytes
    }

    pub(super) fn prune(&self, state: &mut State) {
        let mut compressible: Vec<(bool, u64, AttemptId, usize)> = state
            .attempts
            .iter()
            .filter(|(_, attempt)| {
                obligation(&state.floor, &attempt.phase) == Obligation::Compressible
            })
            .map(|(id, attempt)| {
                let no_key = matches!(
                    attempt.phase,
                    AttemptPhase::NotSent { .. } | AttemptPhase::Abandoned { .. }
                );
                let ordinal = attempt.phase.source().map_or(0, |source| source.ordinal);
                (no_key, ordinal, id.clone(), size((id, attempt)))
            })
            .collect();
        compressible.sort();
        let mut count = compressible.len();
        let mut bytes: usize = compressible.iter().map(|entry| entry.3).sum();
        for (_, _, id, held) in compressible {
            if count <= self.passive && bytes <= self.passive_bytes {
                break;
            }
            count -= 1;
            bytes -= held;
            state.attempts.remove(&id);
            state.rows.retain(|_, owner| *owner != id);
        }
        let live: BTreeSet<u64> = state
            .attempts
            .values()
            .map(|attempt| attempt.ticket.input)
            .collect();
        let fence = &mut state.input_fence;
        state.inputs.retain(|input, _| {
            let kept = live.contains(input);
            if !kept {
                *fence = (*fence).max(*input);
            }
            kept
        });
    }
}

fn size(entry: (&AttemptId, &Attempt)) -> usize {
    serde_json::to_vec(&entry).map_or(0, |bytes| bytes.len())
}
