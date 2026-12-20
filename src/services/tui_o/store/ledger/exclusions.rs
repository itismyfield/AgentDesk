//! Exclusions share their channel, provider and kind across native keys.

use std::collections::{BTreeSet, HashMap};

use super::exclusion_reason::{ExclusionReason, TOOL_CALL_CARD};
use super::{LedgerState, LocalRetryMark, PieceOutcome, latest_fingerprint};
use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKeyRef, UnitKind};
use crate::services::tui_o::size_estimate::map_bytes;

type Prefix = (u64, ShadowProvider, UnitKind);
/// Hashed, not ordered: the writer probes every piece per tick and readers collect into sets.
type NativeExclusions = HashMap<String, ExclusionReason>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Exclusions {
    groups: HashMap<Prefix, NativeExclusions>,
}

impl Exclusions {
    pub(super) fn estimated_bytes(&self) -> usize {
        map_bytes(self.groups.iter(), |(_, entries)| {
            map_bytes(entries.iter(), |(key, reason)| {
                key.len() + reason.owned_bytes()
            })
        })
    }

    fn record(&mut self, key: UnitKey, reason: ExclusionReason) {
        self.groups
            .entry((key.channel_id, key.provider, key.kind))
            .or_default()
            .insert(key.native_key, reason);
    }

    pub(super) fn get(&self, key: UnitKeyRef<'_>) -> Option<&str> {
        self.groups
            .get(&(key.channel_id, key.provider, key.kind))?
            .get(key.native_key)
            .map(ExclusionReason::as_str)
    }

    fn cleared_turn(&self, mark: UnitKeyRef<'_>) -> bool {
        let Some(native_key) = mark.native_key.strip_suffix("#turn") else {
            return false;
        };
        [UnitKind::Body, UnitKind::Tool].into_iter().any(|kind| {
            self.get(UnitKeyRef {
                native_key,
                kind,
                ..mark
            }) == Some(super::CLEAR_REJECTED)
        })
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
}

impl LedgerState {
    pub(super) fn index_prepared(&mut self, serial: u64, key: &UnitKey, index: u32) {
        self.latest_probe
            .insert(latest_fingerprint(key, index), serial);
        if let Some(previous) = self.latest.insert((key.clone(), index), serial) {
            self.budget_roots.remove(&previous);
        }
        self.budget_roots.remove(&serial);
    }

    pub(super) fn index_resolved(&mut self, serial: u64) {
        if let Some(piece) = self.pieces.get(&serial)
            && piece.outcome == Some(PieceOutcome::NotFound)
            && piece.local_retry == Some(LocalRetryMark::Budget)
            && self
                .latest_piece(&piece.unit_key, piece.piece_index)
                .is_some_and(|(latest, _)| latest == serial)
            && self.excluded(&piece.unit_key).is_none()
        {
            self.budget_roots.insert(serial);
        } else {
            self.budget_roots.remove(&serial);
        }
    }

    pub(super) fn record_exclusion(&mut self, key: UnitKey, reason: ExclusionReason) {
        self.budget_roots.retain(|serial| {
            self.pieces
                .get(serial)
                .is_some_and(|piece| piece.unit_key != key)
        });
        self.excluded.record(key, reason);
    }

    /// Native tools whose recorded disposition must survive a runtime switch change.
    pub fn card_tool_keys(&self) -> BTreeSet<UnitKey> {
        self.excluded
            .iter()
            .filter(|(key, reason)| {
                key.kind == UnitKind::Tool
                    && !key.native_key.contains('#')
                    && *reason == TOOL_CALL_CARD
            })
            .map(|(key, _)| key.into_owned())
            .collect()
    }

    /// Historical panel tools and native tool pieces are boundaries, never card backfill.
    pub fn non_card_tool_keys(&self) -> BTreeSet<UnitKey> {
        let excluded = self
            .excluded
            .iter()
            .filter(|(_, reason)| *reason != TOOL_CALL_CARD)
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
            .filter(|(key, _)| !self.excluded.cleared_turn(*key))
            .map(|(key, _)| key.native_key.to_owned())
            .collect()
    }

    pub fn disposed_unit_hashes(&self) -> BTreeSet<u64> {
        self.excluded
            .keys()
            .chain(self.latest.keys().map(|(key, _)| UnitKeyRef::from(key)))
            .filter(|key| matches!(key.kind, UnitKind::Body | UnitKind::Tool))
            .map(UnitKeyRef::unit_hash)
            .collect()
    }
}
