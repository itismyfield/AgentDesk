//! Exclusions share their channel, provider and kind across native keys.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::exclusion_reason::{ExclusionReason, IMAGE_ATTEMPTED, STALE_BACKLOG, TOOL_CALL_CARD};
use super::{LedgerState, PieceOutcome, latest_fingerprint};
use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKeyRef, UnitKind};
use crate::services::tui_o::size_estimate::map_bytes;

const STALE_NOTICE_PREFIX: &str = "#stale_backlog_notice:";

type Prefix = (u64, ShadowProvider, UnitKind);
/// Hashed, not ordered: the writer probes every piece per tick and readers collect into sets.
type NativeExclusions = HashMap<String, ExclusionReason>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Exclusions {
    groups: HashMap<Prefix, NativeExclusions>,
    stale_notices: HashMap<(u64, ShadowProvider), StaleNotices>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct StaleNotices {
    excluded: usize,
    covered: usize,
}

impl Exclusions {
    pub(super) fn estimated_bytes(&self) -> usize {
        map_bytes(self.groups.iter(), |(_, entries)| {
            map_bytes(entries.iter(), |(key, reason)| {
                key.len() + reason.owned_bytes()
            })
        }) + map_bytes(self.stale_notices.iter(), |_| 0)
    }

    fn record(&mut self, key: UnitKey, reason: ExclusionReason) {
        let scope = (key.channel_id, key.provider);
        let stale = reason.as_str() == STALE_BACKLOG;
        let previous = self
            .groups
            .entry((key.channel_id, key.provider, key.kind))
            .or_default()
            .insert(key.native_key, reason);
        if stale
            && previous
                .as_ref()
                .is_none_or(|old| old.as_str() != STALE_BACKLOG)
        {
            self.stale_notices.entry(scope).or_default().excluded += 1;
        }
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
    pub(super) fn index_original(&mut self, serial: u64, key: &UnitKey, index: u32, queued: bool) {
        let previous = self.latest_piece(key, index).map(|(previous, piece)| {
            (
                previous,
                matches!(piece.outcome, Some(PieceOutcome::Rejected(_))),
            )
        });
        let resumes = match previous {
            None => Some(None),
            Some((previous, true)) => Some(self.approval(previous).map(|_| previous)),
            Some((previous, false)) => self.unsent_originals.remove(&previous),
        };
        if queued && let Some(resumes) = resumes {
            self.unsent_originals.insert(serial, resumes);
        }
    }

    pub(super) fn index_prepared(&mut self, serial: u64, key: &UnitKey, index: u32) {
        self.latest_probe
            .insert(latest_fingerprint(key, index), serial);
        if let Some(previous) = self.latest.insert((key.clone(), index), serial) {
            self.budget_roots.remove(&previous);
        }
        self.budget_roots.remove(&serial);
    }

    pub(crate) fn stale_notice(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> Option<(UnitKey, usize)> {
        let scope = (channel, provider);
        let StaleNotices {
            excluded: count,
            covered,
        } = *self.excluded.stale_notices.get(&scope)?;
        (count > covered).then(|| {
            (
                UnitKey {
                    channel_id: channel,
                    provider,
                    native_key: format!("{STALE_NOTICE_PREFIX}{count}"),
                    kind: UnitKind::Tool,
                },
                count - covered,
            )
        })
    }

    pub(super) fn index_resolved(&mut self, serial: u64) {
        if let Some(piece) = self.pieces.get(&serial)
            && piece.piece_index == 0
            && piece.unit_key.kind == UnitKind::Tool
            && piece
                .outcome
                .as_ref()
                .is_some_and(|outcome| !matches!(outcome, PieceOutcome::NotSent))
            && let Some(count) = piece
                .unit_key
                .native_key
                .strip_prefix(STALE_NOTICE_PREFIX)
                .and_then(|count| count.parse::<usize>().ok())
        {
            let scope = (piece.unit_key.channel_id, piece.unit_key.provider);
            let notices = self.excluded.stale_notices.entry(scope).or_default();
            notices.covered = notices.covered.max(count);
        }
        if let Some(piece) = self.pieces.get(&serial)
            && piece.outcome != Some(PieceOutcome::NotSent)
        {
            self.unsent_originals.remove(&serial);
        }
        if let Some(piece) = self.pieces.get(&serial)
            && piece.next_send(serial).is_some()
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
