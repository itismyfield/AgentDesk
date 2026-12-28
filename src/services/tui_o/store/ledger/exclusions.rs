use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;

use super::exclusion_reason::{ExclusionReason, IMAGE_ATTEMPTED, TOOL_CALL_CARD};
use super::{LedgerState, NativeExclusions, PieceOutcome, PieceRecord};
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

    fn remove(&mut self, key: &str) -> bool {
        let updated = self.updates.remove(key).is_some();
        if self.initial.contains_key(key) {
            Arc::make_mut(&mut self.initial).remove(key);
            return true;
        }
        updated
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
    card_calls: hashbrown::HashMap<Arc<UnitKey>, bool, RandomState>,
}

impl Exclusions {
    pub(super) fn estimated_bytes(&self) -> usize {
        map_bytes(self.groups.iter(), |(_, entries)| entries.estimated_bytes())
            + map_bytes(self.card_calls.iter(), |(key, _)| {
                size_of::<UnitKey>() + key.native_key.len()
            })
    }

    pub(super) fn card_member(&mut self, key: &UnitKey) -> Arc<UnitKey> {
        if key.kind != UnitKind::Tool {
            return Arc::new(key.clone());
        }
        let (member, _) = self
            .card_calls
            .raw_entry_mut()
            .from_key(key)
            .or_insert_with(|| (Arc::new(key.clone()), false));
        Arc::clone(member)
    }

    fn record(&mut self, key: UnitKey, reason: ExclusionReason) -> Option<Arc<UnitKey>> {
        let prefix = (key.channel_id, key.provider, key.kind);
        if key.kind == UnitKind::Tool {
            if reason.as_str() == TOOL_CALL_CARD {
                let replaced = self
                    .groups
                    .get_mut(&prefix)
                    .is_some_and(|entries| entries.remove(&key.native_key));
                let (member, excluded) = self
                    .card_calls
                    .raw_entry_mut()
                    .from_key(&key)
                    .or_insert_with(|| (Arc::new(key), false));
                let first = !*excluded && !replaced;
                *excluded = true;
                return first.then(|| Arc::clone(member));
            }
            if let Some(excluded) = self.card_calls.get_mut(&key) {
                *excluded = false;
            }
        }
        self.groups
            .entry(prefix)
            .or_default()
            .insert(key.native_key.into_boxed_str(), reason);
        None
    }

    pub(super) fn get(&self, key: &UnitKey) -> Option<&str> {
        if key.kind == UnitKind::Tool && self.card_calls.get(key) == Some(&true) {
            return Some(TOOL_CALL_CARD);
        }
        self.native_reason(key.into())
    }

    fn native_reason(&self, key: UnitKeyRef<'_>) -> Option<&str> {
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
            self.native_reason(UnitKeyRef {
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
            .chain(
                self.card_exclusions()
                    .map(|key| (key.into(), TOOL_CALL_CARD)),
            )
    }

    fn card_exclusions(&self) -> impl Iterator<Item = &UnitKey> {
        self.card_calls
            .iter()
            .filter_map(|(key, excluded)| excluded.then_some(key.as_ref()))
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

    pub(super) fn index_prepared(&mut self, serial: u64, piece: PieceRecord) {
        let queued = piece.local_retry.is_none();
        let hasher = &self.latest.hasher;
        let serials = &mut self.latest.serials;
        if let Some(old) = self.pieces.insert(serial, Box::new(piece))
            && let Ok(entry) =
                serials.find_entry(hasher.hash_one(old.identity()), |&id| id == serial)
        {
            entry.remove();
        }
        let key = self.pieces[&serial].identity();
        let mut previous = None;
        serials
            .entry(
                hasher.hash_one(key),
                |id| self.pieces[id].identity() == key,
                |id| hasher.hash_one(self.pieces[id].identity()),
            )
            .and_modify(|&mut id| previous = Some(id))
            .insert(serial);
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
        if let Some(member) = self.excluded.record(key, reason) {
            self.tool_cards.observe_member(member);
        }
    }

    pub(in crate::services::tui_o) fn settled_exclusion(&self, key: &UnitKey, index: u32) -> bool {
        self.excluded(key).is_some() && self.unsent_original(key, index).is_none()
    }

    pub fn card_tool_keys(&self) -> BTreeSet<UnitKey> {
        self.card_tools().cloned().collect()
    }

    pub(crate) fn card_tools(&self) -> impl Iterator<Item = &UnitKey> {
        self.excluded
            .card_exclusions()
            .filter(|key| !key.native_key.contains('#'))
    }

    pub fn non_card_tool_keys(&self) -> BTreeSet<UnitKey> {
        let excluded = self
            .excluded
            .iter()
            .filter(|(_, reason)| *reason != TOOL_CALL_CARD)
            .map(|(key, _)| key);
        excluded
            .chain(
                self.latest_pieces()
                    .map(|piece| UnitKeyRef::from(&piece.unit_key)),
            )
            .filter(|key| key.kind == UnitKind::Tool && !key.native_key.contains('#'))
            .map(UnitKeyRef::into_owned)
            .collect()
    }

    pub(crate) fn started_bodies(&self, wanted: impl Fn(&str) -> bool) -> HashSet<UnitKey> {
        self.latest_pieces()
            .filter(|piece| {
                piece.piece_index == 0
                    && piece.unit_key.kind == UnitKind::Body
                    && (wanted(&piece.unit_key.native_key) || piece.has_thinking_label())
            })
            .map(|piece| piece.unit_key.clone())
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
            .chain(
                self.latest_pieces()
                    .map(|piece| UnitKeyRef::from(&piece.unit_key)),
            )
            .filter(|key| matches!(key.kind, UnitKind::Body | UnitKind::Tool))
            .map(UnitKeyRef::unit_hash)
            .collect()
    }
}
