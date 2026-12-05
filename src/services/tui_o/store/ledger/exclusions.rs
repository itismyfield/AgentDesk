//! Exclusions share their channel, provider and kind across native keys.

use std::collections::{BTreeMap, BTreeSet};

use super::LedgerState;
use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKeyRef, UnitKind};
use crate::services::tui_o::writer::turn_summary::unit_hash;

type Prefix = (u64, ShadowProvider, UnitKind);
type NativeExclusions = BTreeMap<String, String>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Exclusions {
    groups: BTreeMap<Prefix, NativeExclusions>,
}

impl Exclusions {
    pub(super) fn record(&mut self, key: UnitKey, reason: String) {
        self.groups
            .entry((key.channel_id, key.provider, key.kind))
            .or_default()
            .insert(key.native_key, reason);
    }

    pub(super) fn get(&self, key: &UnitKey) -> Option<&str> {
        self.groups
            .get(&(key.channel_id, key.provider, key.kind))?
            .get(key.native_key.as_str())
            .map(String::as_str)
    }

    fn iter(&self) -> impl Iterator<Item = (UnitKeyRef<'_>, &str)> {
        self.groups
            .iter()
            .flat_map(|(&(channel_id, provider, kind), entries)| {
                entries.iter().map(move |(native_key, reason)| {
                    let key = UnitKeyRef {
                        channel_id,
                        provider,
                        native_key,
                        kind,
                    };
                    (key, reason.as_str())
                })
            })
    }

    pub(super) fn keys(&self) -> impl Iterator<Item = UnitKeyRef<'_>> {
        self.iter().map(|(key, _)| key)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// Occupied key bytes and map headers, excluding values and tree node overhead.
    #[cfg(test)]
    pub(super) fn key_storage_bytes(&self) -> usize {
        size_of_val(self)
            + self.groups.len() * size_of::<(Prefix, NativeExclusions)>()
            + self
                .groups
                .values()
                .flat_map(BTreeMap::keys)
                .map(|key| size_of_val(key) + key.capacity())
                .sum::<usize>()
    }
}

impl LedgerState {
    /// Native tools whose recorded disposition must survive a runtime switch change.
    pub fn card_tool_keys(&self) -> BTreeSet<UnitKey> {
        self.excluded
            .iter()
            .filter(|(key, reason)| {
                key.kind == UnitKind::Tool
                    && !key.native_key.contains('#')
                    && *reason == "tool_call_card"
            })
            .map(|(key, _)| key.into_owned())
            .collect()
    }

    /// Historical panel tools and native tool pieces are boundaries, never card backfill.
    pub fn non_card_tool_keys(&self) -> BTreeSet<UnitKey> {
        let excluded = self
            .excluded
            .iter()
            .filter(|(_, reason)| *reason != "tool_call_card")
            .map(|(key, _)| key);
        excluded
            .chain(self.latest.keys().map(|(key, _)| UnitKeyRef::from(key)))
            .filter(|key| key.kind == UnitKind::Tool && !key.native_key.contains('#'))
            .map(UnitKeyRef::into_owned)
            .collect()
    }

    pub fn summary_turn_marks(&self) -> BTreeSet<String> {
        self.excluded
            .iter()
            .filter(|(_, reason)| *reason == "turn_summary_open")
            .map(|(key, _)| key.native_key.to_owned())
            .collect()
    }

    pub fn disposed_unit_hashes(&self) -> BTreeSet<u64> {
        self.excluded
            .keys()
            .chain(self.latest.keys().map(|(key, _)| UnitKeyRef::from(key)))
            .filter(|key| matches!(key.kind, UnitKind::Body | UnitKind::Tool))
            .map(unit_hash)
            .collect()
    }
}
