use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use super::exclusion_reason::{ExclusionReason, IMAGE_ATTEMPTED, TOOL_CALL_CARD};
use super::{LedgerState, NativeExclusions, PieceOutcome};
use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKeyRef, UnitKind};
use crate::services::tui_o::size_estimate::map_bytes;

type Prefix = (u64, ShadowProvider, UnitKind);

impl PartialEq for NativeExclusions {
    fn eq(&self, other: &Self) -> bool {
        self.iter().count() == other.iter().count()
            && self
                .iter()
                .all(|(key, value)| other.get(key) == Some(value))
    }
}

impl NativeExclusions {
    fn insert(&mut self, key: Box<str>, reason: ExclusionReason) {
        let entries = if self.updates.is_empty()
            && let Some(entries) = Arc::get_mut(&mut self.initial)
        {
            entries
        } else {
            &mut self.updates
        };
        entries.insert(key, reason);
    }

    fn get(&self, key: &str) -> Option<&ExclusionReason> {
        self.updates.get(key).or_else(|| self.initial.get(key))
    }

    pub(in crate::services::tui_o) fn contains(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    fn iter(&self) -> impl Iterator<Item = (&str, &ExclusionReason)> {
        self.initial
            .iter()
            .filter(|(key, _)| !self.updates.contains_key(*key))
            .chain(self.updates.iter())
            .map(|(key, reason)| (key.as_ref(), reason))
    }

    fn estimated_bytes(&self) -> usize {
        [&*self.initial, &self.updates]
            .into_iter()
            .map(|map| map_bytes(map.iter(), |(key, reason)| key.len() + reason.owned_bytes()))
            .sum()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Exclusions {
    groups: HashMap<Prefix, NativeExclusions>,
}

impl Exclusions {
    pub(super) fn estimated_bytes(&self) -> usize {
        map_bytes(self.groups.iter(), |(_, entries)| entries.estimated_bytes())
    }

    fn record(&mut self, key: UnitKey, reason: ExclusionReason) {
        self.groups
            .entry((key.channel_id, key.provider, key.kind))
            .or_default()
            .insert(key.native_key.into_boxed_str(), reason);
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
    pub(in crate::services::tui_o) fn has_cleared_rejection(&self) -> bool {
        self.excluded
            .iter()
            .any(|(_, reason)| reason == super::CLEAR_REJECTED)
    }

    pub(in crate::services::tui_o) fn committed_tool_results(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> NativeExclusions {
        self.excluded
            .groups
            .get(&(channel, provider, UnitKind::ToolResult))
            .cloned()
            .unwrap_or_default()
    }

    pub(super) fn index_prepared(&mut self, serial: u64, key: &UnitKey, index: u32, queued: bool) {
        let previous = self.latest.insert((key.clone(), index), serial);
        self.budget_roots.remove(&serial);
        let previous = previous.and_then(|id| {
            self.budget_roots.remove(&id);
            self.pieces.get(&id).map(|piece| (id, &piece.outcome))
        });
        let resumes = match previous {
            None => Some(None),
            Some((id, Some(PieceOutcome::Rejected(_)))) => Some(self.approval(id).map(|_| id)),
            Some((id, _)) => self.unsent_originals.remove(&id),
        };
        if queued && let Some(resumes) = resumes {
            self.unsent_originals.insert(serial, resumes);
        }
    }

    pub(super) fn index_resolved(&mut self, serial: u64) {
        if let Some(piece) = self.pieces.get(&serial)
            && piece.outcome != Some(PieceOutcome::NotSent)
        {
            self.unsent_originals.remove(&serial);
        }
        if let Some(piece) = self.pieces.get(&serial)
            && piece.next_send(serial).is_some()
            && (!piece.needs_origin()
                || (self.reply_to(serial).is_some() && self.output_origin(serial).is_none()))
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
        let other_unit = |serial: &u64| {
            self.pieces
                .get(serial)
                .is_some_and(|piece| piece.unit_key != key)
        };
        self.budget_roots.retain(other_unit);
        if reason.as_str() != IMAGE_ATTEMPTED {
            self.unsent_originals.retain(|serial, _| other_unit(serial));
        }
        self.excluded.record(key, reason);
    }

    pub(in crate::services::tui_o) fn settled_exclusion(&self, key: &UnitKey, index: u32) -> bool {
        self.excluded(key).is_some() && self.unsent_original(key, index).is_none()
    }

    pub fn card_tool_keys(&self) -> BTreeSet<UnitKey> {
        self.card_tools().collect()
    }

    pub(crate) fn card_tools(&self) -> impl Iterator<Item = UnitKey> {
        self.excluded
            .iter()
            .filter(|(key, reason)| {
                key.kind == UnitKind::Tool
                    && !key.native_key.contains('#')
                    && *reason == TOOL_CALL_CARD
            })
            .map(|(key, _)| key.into_owned())
    }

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

    pub(crate) fn started_bodies(&self, wanted: impl Fn(&str) -> bool) -> HashSet<UnitKey> {
        self.latest
            .iter()
            .filter(|((key, index), serial)| {
                *index == 0
                    && key.kind == UnitKind::Body
                    && (wanted(&key.native_key)
                        || self
                            .pieces
                            .get(*serial)
                            .is_some_and(|piece| piece.has_thinking_label()))
            })
            .map(|((key, _), _)| key.clone())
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
