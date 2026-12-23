use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

use crate::services::provider::ProviderKind;

type Key = (String, u64);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub writable_inflight_load_calls: usize,
    pub readonly_inflight_load_calls: usize,
    pub compatibility_backfill_attempts: usize,
    pub(in crate::services::discord) events: BTreeMap<&'static str, usize>,
}

impl Snapshot {
    pub fn event_count(&self, event: &'static str) -> usize {
        self.events.get(event).copied().unwrap_or_default()
    }

    fn since(&self, baseline: &Self) -> Self {
        Self {
            writable_inflight_load_calls: self.writable_inflight_load_calls
                - baseline.writable_inflight_load_calls,
            readonly_inflight_load_calls: self.readonly_inflight_load_calls
                - baseline.readonly_inflight_load_calls,
            compatibility_backfill_attempts: self.compatibility_backfill_attempts
                - baseline.compatibility_backfill_attempts,
            events: self
                .events
                .iter()
                .filter_map(|(event, count)| {
                    let count = count - baseline.event_count(event);
                    (count > 0).then_some((*event, count))
                })
                .collect(),
        }
    }
}

#[derive(Default)]
struct Observations {
    process: Snapshot,
    keys: HashMap<Key, Snapshot>,
    guarded: HashSet<Key>,
}

static OBSERVATIONS: LazyLock<Mutex<Observations>> = LazyLock::new(Mutex::default);

pub struct Guard {
    key: Key,
    key_baseline: Snapshot,
    process_baseline: Snapshot,
}

impl Guard {
    pub fn new(provider: &ProviderKind, channel_id: u64) -> Self {
        let key = (provider.as_str().to_owned(), channel_id);
        let mut observations = OBSERVATIONS.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            observations.guarded.insert(key.clone()),
            "overlapping observation guards"
        );
        Self {
            key_baseline: observations.keys.get(&key).cloned().unwrap_or_default(),
            process_baseline: observations.process.clone(),
            key,
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        OBSERVATIONS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys
            .get(&self.key)
            .cloned()
            .unwrap_or_default()
            .since(&self.key_baseline)
    }

    pub fn raw_process_snapshot(&self) -> Snapshot {
        raw_process_totals().since(&self.process_baseline)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        OBSERVATIONS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .guarded
            .remove(&self.key);
    }
}

pub(in crate::services::discord) fn raw_process_totals() -> Snapshot {
    OBSERVATIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .process
        .clone()
}

pub fn key_totals(provider: &ProviderKind, channel_id: u64) -> Snapshot {
    OBSERVATIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys
        .get(&(provider.as_str().to_owned(), channel_id))
        .cloned()
        .unwrap_or_default()
}

fn update(provider: &ProviderKind, channel_id: u64, update: impl Fn(&mut Snapshot)) {
    let mut observations = OBSERVATIONS.lock().unwrap_or_else(|e| e.into_inner());
    update(&mut observations.process);
    update(
        observations
            .keys
            .entry((provider.as_str().to_owned(), channel_id))
            .or_default(),
    );
}

pub(super) fn writable_load(provider: &ProviderKind, channel_id: u64) {
    update(provider, channel_id, |s| {
        s.writable_inflight_load_calls += 1
    });
}

pub(super) fn read_only_load(provider: &ProviderKind, channel_id: u64) {
    update(provider, channel_id, |s| {
        s.readonly_inflight_load_calls += 1
    });
}

pub(super) fn backfill_attempt(provider: &ProviderKind, channel_id: u64) {
    update(provider, channel_id, |s| {
        s.compatibility_backfill_attempts += 1
    });
}

pub fn record_event(provider: &ProviderKind, channel_id: u64, event: &'static str) {
    update(provider, channel_id, |s| {
        *s.events.entry(event).or_default() += 1;
    });
}
