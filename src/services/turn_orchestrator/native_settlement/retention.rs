use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::phase::SourceId;
use super::{Attempt, AttemptId, AttemptPhase, Command, MigrationDrain, SettlementEvent, State};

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
    pub(super) sources: BTreeMap<SourceId, u64>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        with = "super::store::pairs"
    )]
    pub(super) routes: BTreeMap<SourceId, super::SourceRoute>,
    closed: BTreeSet<u64>,
    through: u64,
}

impl Floor {
    pub(super) fn register(&mut self, source: &SourceId, ordinal: u64) {
        self.sources.entry(source.clone()).or_insert(ordinal);
    }

    pub(super) fn register_route(&mut self, source: &SourceId, ordinal: u64) {
        self.sources
            .entry(source.clone())
            .and_modify(|old| *old = (*old).max(ordinal))
            .or_insert(ordinal);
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

pub(super) fn obligation(floor: &Floor, attempt: &Attempt) -> Obligation {
    if attempt
        .attribution
        .as_ref()
        .and_then(|a| a.live.as_ref())
        .is_some_and(|live| live.queue_refusal.is_some() || live.source_grant.is_some())
    {
        return Obligation::Debt;
    }
    let phase = &attempt.phase;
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

impl MigrationDrain {
    pub(super) fn freeze(state: &State, normalized_bytes: usize) -> Result<Self, String> {
        let mut frozen = Self {
            inputs: state.inputs.keys().copied().collect(),
            attempts: state.attempts.keys().cloned().collect(),
            sources: state.floor.sources.clone(),
            normalized_bytes: normalized_bytes as u64,
            quota: u64::MAX,
        };
        let metadata = serde_json::to_vec(&frozen).map_err(|error| error.to_string())?;
        let envelope_and_counters = 128 + 21 * frozen.sources.len() as u128;
        let total = normalized_bytes as u128
            + metadata.len() as u128
            + envelope_and_counters
            + frozen.completion_reserve(state)?;
        frozen.quota = u64::try_from(total).map_err(|error| error.to_string())?;
        Ok(frozen)
    }

    pub(super) fn permits(&self, state: &State, event: &SettlementEvent) -> bool {
        match event {
            SettlementEvent::Plan {
                attempt, ticket, ..
            } => {
                self.inputs.contains(&ticket.input)
                    && self.attempts.contains(attempt)
                    && state.attempts.contains_key(attempt)
            }
            SettlementEvent::Attempt { attempt, command } => {
                state.attempts.get(attempt).is_some_and(|held| {
                    self.attempts.contains(attempt)
                        && self.inputs.contains(&held.ticket.input)
                        && match command {
                            Command::BindSource(handle) => {
                                matches!(held.phase, AttemptPhase::Keyed { source: None, .. })
                                    && self.sources.get(&handle.source) == Some(&handle.ordinal)
                            }
                            Command::MarkKeyed => held.phase.may_have_sent(),
                            Command::RecordReceipt(row) => self.sources.contains_key(&row.source),
                            _ => true,
                        }
                })
            }
            SettlementEvent::CloseSource { ordinal } => self.sources.values().any(|n| n == ordinal),
            SettlementEvent::Effect(event) => self.attempts.contains(event.attempt()),
            SettlementEvent::Clear(_) | SettlementEvent::NativeControl(_) => true,
            #[cfg(unix)]
            SettlementEvent::RecordObservedBarrier { attempt, .. } => {
                self.attempts.contains(attempt)
            }
            SettlementEvent::CompactDrain => true,
            #[cfg(unix)]
            SettlementEvent::StageSourceGrant { .. }
            | SettlementEvent::BindExactSource { .. }
            | SettlementEvent::SealSource { .. }
            | SettlementEvent::ReleaseSource { .. }
            | SettlementEvent::RecordExactMembership { .. }
            | SettlementEvent::AdvanceExactSource { .. }
            | SettlementEvent::ConfirmNativeRefusal(_)
            | SettlementEvent::AckNativeRefusal(_)
            | SettlementEvent::AbandonNativeUnkeyed(_) => false,
        }
    }

    pub(super) fn completion_reserve(&self, state: &State) -> Result<u128, String> {
        const PHASE_AND_ROW_FIELDS: u128 = 1024;
        fn width(value: &impl Serialize) -> Result<u128, String> {
            serde_json::to_vec(value)
                .map(|v| v.len() as u128)
                .map_err(|e| e.to_string())
        }
        let mut widest = 0;
        for (source, ordinal) in &self.sources {
            if state.floor.admits(*ordinal) {
                widest = widest.max(width(source)?);
            }
        }
        let mut bytes = 0;
        let mut largest_rival = 0;
        let mut remaining_barriers = 0;
        for (id, attempt) in &state.attempts {
            let phase = &attempt.phase;
            if obligation(&state.floor, attempt) == Obligation::Debt {
                bytes += PHASE_AND_ROW_FIELDS;
            }
            let source = match phase.source() {
                Some(handle) => width(&handle.source)?,
                None if widest > 0 && matches!(phase, AttemptPhase::Keyed { .. }) => {
                    bytes += widest;
                    widest
                }
                None => continue,
            };
            let pair = width(id)? + source;
            largest_rival = largest_rival.max(pair);
            if matches!(
                phase,
                AttemptPhase::Keyed { .. } | AttemptPhase::Receipted { .. }
            ) {
                let remaining = 2 - phase.receipts().map_or(0, BTreeMap::len);
                bytes += 2 * remaining as u128 * pair;
                remaining_barriers += 1;
            }
        }
        Ok(bytes
            + largest_rival * remaining_barriers
            + state
                .effects
                .values()
                .filter(|debt| debt.next().is_some())
                .count() as u128
                * 512)
    }
}

impl Budget {
    pub(super) fn normal(&self, state: &State, bytes: u128) -> bool {
        if bytes > self.candidate_bytes as u128 || !self.admits(state) {
            return false;
        }
        let passive = state
            .attempts
            .iter()
            .filter(|(_, a)| obligation(&state.floor, a) == Obligation::Compressible);
        passive.clone().count() <= self.passive
            && passive.map(size).sum::<usize>() <= self.passive_bytes
    }

    pub(super) fn admits(&self, state: &State) -> bool {
        let held: Vec<usize> = state
            .attempts
            .iter()
            .filter(|(_, attempt)| obligation(&state.floor, attempt) != Obligation::Compressible)
            .map(size)
            .collect();
        let effect_bytes: usize = state
            .effects
            .iter()
            .filter(|(_, debt)| debt.next().is_some())
            .map(|entry| packed_size(&entry))
            .sum();
        let clear_bytes = state.clear.as_ref().map_or(0, packed_size);
        held.len() <= self.debt
            && held.iter().sum::<usize>() + effect_bytes + clear_bytes + state.controls.size()
                <= self.debt_bytes
    }

    pub(super) fn prune(&self, state: &mut State, excess: usize) {
        let mut compressible: Vec<(bool, u64, AttemptId, usize)> = state
            .attempts
            .iter()
            .filter(|(id, attempt)| {
                obligation(&state.floor, attempt) == Obligation::Compressible
                    && !state
                        .clear
                        .as_ref()
                        .is_some_and(|clear| !clear.confirmed() && clear.covers(id))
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
        let target = self.passive_bytes.min(bytes.saturating_sub(excess));
        for (_, _, id, held) in compressible {
            if count <= self.passive && bytes <= target {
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
            .flat_map(Attempt::originals)
            .collect();
        let fence = &mut state.input_fence;
        state.inputs.retain(|input, _| {
            let kept = live.contains(input);
            if !kept {
                *fence = (*fence).max(*input);
            }
            kept
        });
        let inputs = &state.inputs;
        let attempts = &state.attempts;
        state.controls.retain(
            state.input_fence,
            |input| inputs.contains_key(&input),
            |attempt| attempts.contains_key(attempt),
        );
    }
}

fn size(entry: (&AttemptId, &Attempt)) -> usize {
    serde_json::to_vec(&entry).map_or(0, |bytes| bytes.len())
}

fn packed_size(value: &impl Serialize) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len())
}
