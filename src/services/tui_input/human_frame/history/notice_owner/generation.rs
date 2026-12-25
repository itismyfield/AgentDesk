//! Pending work is revisited only after an observable dependency change or a bounded retry; a
//! retry that finds the same dependencies again waits twice as long, up to a minute.
use super::*;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::store::ledger::input_notices::RecordId;
use crate::services::tui_prompt_dedupe::binding_events;
use std::task::Poll;
use tokio::time::{Duration, Instant};

const RETRY_FIRST: Duration = Duration::from_secs(5);
const RETRY_LIMIT: Duration = Duration::from_secs(60);

/// The wait before the retry that follows `repeats` retries with unchanged dependencies.
pub(super) fn retry_delay(repeats: u32) -> Duration {
    RETRY_FIRST
        .saturating_mul(1 << repeats.min(4))
        .min(RETRY_LIMIT)
}

pub(crate) fn fingerprint(path: &Path) -> Option<Fingerprint> {
    #[cfg(any(test, feature = "test-support"))]
    super::context_observation::tests::stat(path);
    Fingerprint::of(&crate::services::tui_o::shadow::capture::stat::path(path).ok()?).ok()
}

#[derive(Clone, PartialEq, Eq)]
struct Dependencies {
    history: Option<Fingerprint>,
    channel_revision: Option<Poll<Option<u64>>>,
    native: Option<Fingerprint>,
    binding: Option<Fingerprint>,
    through: u64,
    prefix: String,
    contexts: Vec<(PathBuf, Option<Fingerprint>)>,
}

struct Kept {
    dependencies: Dependencies,
    revision: u64,
    retry: Option<Instant>,
    quick_retry: bool,
    /// Retries already spent on these same dependencies and revision.
    repeats: u32,
}

#[derive(Default)]
pub(crate) struct WorkCache {
    records: HashMap<RecordId, Kept>,
    channel_revision: Option<Poll<Option<u64>>>,
    binding: Option<PathBuf>,
    delivery: HashMap<RecordId, Instant>,
}

impl WorkCache {
    #[cfg(unix)]
    pub(crate) fn use_channel(&mut self, revision: Poll<Option<u64>>) {
        self.channel_revision = Some(revision);
    }

    pub(crate) fn reevaluate_source(&mut self, source: &SourceId) {
        self.records.retain(|(kept, _, _), _| kept != source);
    }

    pub(crate) fn select(&mut self, store: &ChannelStore, owners: &Batch) -> HashSet<RecordId> {
        if self.binding.is_none() {
            self.binding = binding_events::log_path(store.init().channel)
                .ok()
                .flatten();
        }
        let state = store.ledger().input_notices();
        let open = |id: &RecordId| {
            state
                .evidence
                .get(id)
                .is_some_and(|e| e.raw_record().is_some() && !state.terminal(store.ledger(), id, e))
        };
        self.records.retain(|id, _| open(id));
        self.delivery.retain(|id, _| open(id));
        let mut selected = HashSet::new();
        for (id, deps, revision) in self.survey(store, owners) {
            let kept = self.records.get(id);
            let same =
                kept.is_some_and(|kept| kept.dependencies == deps && kept.revision == revision);
            let unchanged =
                same && kept.is_some_and(|kept| kept.retry.is_none_or(|at| Instant::now() < at));
            if !unchanged {
                let quick_retry = same && kept.is_some_and(|kept| kept.quick_retry);
                let repeats = kept.filter(|_| same).map_or(0, |kept| kept.repeats);
                selected.insert(id.clone());
                self.records.insert(
                    id.clone(),
                    Kept {
                        dependencies: deps,
                        revision,
                        retry: None,
                        quick_retry,
                        repeats,
                    },
                );
            }
        }
        selected
    }

    /// Whether [`Self::select`] would pick nothing now: each unsettled record waits on its retry or
    /// on a dependency that has not changed. Reads stamps only and keeps no state.
    pub(crate) fn waiting(&self, store: &ChannelStore, owners: &Batch) -> bool {
        self.survey(store, owners)
            .into_iter()
            .all(|(id, deps, revision)| {
                self.binding.is_some()
                    && self.records.get(id).is_some_and(|kept| {
                        kept.dependencies == deps
                            && kept.revision == revision
                            && kept.retry.is_none_or(|at| Instant::now() < at)
                    })
            })
    }

    /// Each unsettled record with its dependencies as they are now and its revision.
    fn survey<'s>(
        &self,
        store: &'s ChannelStore,
        owners: &Batch,
    ) -> Vec<(&'s RecordId, Dependencies, u64)> {
        let state = store.ledger().input_notices();
        let mut open = state
            .evidence
            .iter()
            .filter_map(|(id, evidence)| {
                evidence.raw_record()?;
                if state.terminal(store.ledger(), id, evidence) {
                    return None;
                }
                let revision = state.revision(id);
                let unchanged_debt = state.unresolved.contains_key(id)
                    && self
                        .records
                        .get(id)
                        .is_some_and(|kept| kept.revision == revision);
                (!unchanged_debt).then_some((id, revision))
            })
            .peekable();
        if open.peek().is_none() {
            return Vec::new();
        }
        let history = (self.channel_revision.is_none() && legacy_notice_reader())
            .then(|| path().ok().as_deref().and_then(fingerprint))
            .flatten();
        let binding = self.binding.as_deref().and_then(fingerprint);
        let mut fingerprints = super::context_observation::Observations::default();
        let mut sources = HashMap::new();
        open.map(|(id, revision)| {
            let deps = sources.entry(&id.0).or_insert_with(|| {
                let cursor = store.cursor(&id.0);
                let contexts = context_dependencies(
                    owners
                        .scopes
                        .iter()
                        .filter(|s| s.origin.record.source == id.0)
                        .flat_map(|s| s.executions.keys()),
                    &mut fingerprints,
                );
                Dependencies {
                    history: history.clone(),
                    channel_revision: self.channel_revision,
                    native: fingerprint(&id.0.path),
                    binding: binding.clone(),
                    through: cursor.map_or(0, |c| c.captured_through),
                    prefix: cursor.map_or(String::new(), |c| c.prefix_hash.clone()),
                    contexts,
                }
            });
            (id, deps.clone(), revision)
        })
        .collect()
    }

    pub(crate) fn track_contexts(
        &mut self,
        owners: &Batch,
        selected: &HashSet<RecordId>,
        state: &crate::services::tui_o::store::ledger::input_notices::NoticeState,
    ) {
        let mut fingerprints = super::context_observation::Observations::default();
        for id in selected {
            if let Some(kept) = self.records.get_mut(id) {
                let contexts = context_dependencies(
                    owners
                        .scopes
                        .iter()
                        .filter(|s| s.origin.record.source == id.0)
                        .flat_map(|s| s.executions.keys()),
                    &mut fingerprints,
                );
                kept.dependencies.contexts = contexts;
                kept.revision = state.revision(id);
            }
        }
    }

    pub(crate) fn delivery_ready(&self, id: &RecordId) -> bool {
        self.delivery.get(id).is_none_or(|at| Instant::now() >= *at)
    }

    pub(crate) fn defer_delivery(&mut self, id: RecordId) {
        self.retry(&id, false);
        self.delivery
            .insert(id, Instant::now() + Duration::from_secs(5));
    }

    pub(crate) fn retry(&mut self, id: &RecordId, transient: bool) {
        if let Some(kept) = self.records.get_mut(id) {
            let delay = if transient && !kept.quick_retry {
                kept.quick_retry = true;
                Duration::ZERO
            } else {
                let delay = retry_delay(kept.repeats);
                kept.repeats = kept.repeats.saturating_add(1);
                delay
            };
            kept.retry = Some(Instant::now() + delay);
        }
    }
}

fn context_dependencies<'a>(
    paths: impl Iterator<Item = &'a PathBuf>,
    fingerprints: &mut super::context_observation::Observations,
) -> Vec<(PathBuf, Option<Fingerprint>)> {
    let mut paths: Vec<_> = paths.collect();
    paths.sort_unstable();
    paths.dedup();
    paths
        .into_iter()
        .map(|path| (path.clone(), fingerprints.stamp(path)))
        .collect()
}

#[cfg(test)]
mod tests;
